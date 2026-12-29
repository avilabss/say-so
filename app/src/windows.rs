//! What Windows has for the crate: its version, an HTTP client, and a log of how programs ended.
use crate::messages::{Crash, Mistake, Place};
use crate::{App, Device, Platform, Posted, SaySo, SystemCrash, catch};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::System::EventLog::*;
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

/// Milliseconds, for each step of a request. Long enough for a bad connection, and nobody waits for it
const TIMEOUT: i32 = 15_000;
/// Windows counts time in steps of 100 nanoseconds since 1601
const STEPS_TO_1970: u64 = 116_444_736_000_000_000;
const STEPS_A_MILLISECOND: u64 = 10_000;

pub struct Windows;

impl Platform for Windows {
    fn device(&self) -> Device {
        let mut version = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        // SAFETY: fills in what it gets, which says how large it is
        unsafe { RtlGetVersion(&mut version) };
        let build = version.dwBuildNumber;
        Device {
            system: "windows".into(),
            version: format!("{}.{}.{build}", version.dwMajorVersion, version.dwMinorVersion),
            // Windows 11 still calls itself 10, from build 22000 on
            main_version: Some(if build >= 22_000 { 11 } else { version.dwMajorVersion as u8 }),
            model: None,
            notes_native_crashes: false,
        }
    }

    fn post(&self, url: String, body: Vec<u8>) -> Posted {
        // SAFETY: each call gets what the one before returned, and texts that end in a zero
        unsafe { post(&url, &body) }
    }

    /// Of what no handler in the process gets to see, such as `abort` in C++ or an error that .NET ends the program for. The
    /// log tells only the last place. These are of all programs, and `collect` picks this app's.
    fn crashes(&self, after: i64) -> Vec<SystemCrash> {
        // SAFETY: as with `post`
        unsafe { logged_crashes(after) }.unwrap_or_default()
    }
}

struct Handle(*mut std::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by WinHTTP, and closed only here
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe fn post(url: &str, body: &[u8]) -> Posted {
    let is_open = |handle: *mut std::ffi::c_void| (!handle.is_null()).then_some(Handle(handle));
    // SAFETY: see above
    unsafe {
        let url: Vec<u16> = wide(url);
        let mut parts = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: u32::MAX, // Asks for a place in `url` instead of a copy
            dwUrlPathLength: u32::MAX,
            ..Default::default()
        };
        if WinHttpCrackUrl(url.as_ptr(), 0, 0, &mut parts) == 0 {
            return Posted::NotSent;
        }
        let host: Vec<u16> =
            std::slice::from_raw_parts(parts.lpszHostName, parts.dwHostNameLength as usize).iter().copied().chain([0]).collect();
        let is_secure = if parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS { WINHTTP_FLAG_SECURE } else { 0 };

        let agent = wide("say-so");
        let session = WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
        let Some(session) = is_open(session) else { return Posted::NotSent };
        WinHttpSetTimeouts(session.0, TIMEOUT, TIMEOUT, TIMEOUT, TIMEOUT);
        let Some(server) = is_open(WinHttpConnect(session.0, host.as_ptr(), parts.nPort, 0)) else { return Posted::NotSent };
        let verb = wide("POST");
        let request = WinHttpOpenRequest(server.0, verb.as_ptr(), parts.lpszUrlPath, null(), null(), null(), is_secure);
        let Some(request) = is_open(request) else { return Posted::NotSent };
        // None of the person's own passwords and certificates either
        let without =
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_KEEP_ALIVE;
        let has_without = WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&raw const without).cast(),
            size_of_val(&without) as u32,
        );
        if has_without == 0 {
            return Posted::NotSent;
        }

        let headers = wide("Content-Type: application/json");
        // The body goes by itself, so that all that fails before it is known not to have arrived
        if WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, null(), 0, body.len() as u32, 0) == 0 {
            return Posted::NotSent;
        }
        let is_sent = WinHttpWriteData(request.0, body.as_ptr().cast(), body.len() as u32, &mut 0) != 0;
        if !is_sent || WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            // With a secure connection some of this only shows now
            let never_connected = [ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_NAME_NOT_RESOLVED, ERROR_WINHTTP_SECURE_FAILURE];
            return if never_connected.contains(&GetLastError()) { Posted::NotSent } else { Posted::NoAnswer };
        }
        let mut status = 0_u32;
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        if WinHttpQueryHeaders(request.0, what, null(), (&raw mut status).cast(), &mut 4, null_mut()) == 0 {
            return Posted::NoAnswer;
        }
        let mut answer = vec![0; 1024]; // The server's longest answer has 25 bytes
        let mut len = 0;
        while len < answer.len() {
            let mut more = 0;
            let rest = &mut answer[len..];
            if WinHttpReadData(request.0, rest.as_mut_ptr().cast(), rest.len() as u32, &mut more) == 0 || more == 0 {
                break;
            }
            len += more as usize;
        }
        answer.truncate(len);
        Posted::Answered { status: status as u16, body: answer }
    }
}

struct Event(EVT_HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: opened by the event log, and closed only here
        unsafe { EvtClose(self.0) };
    }
}

unsafe fn logged_crashes(after: i64) -> Option<Vec<SystemCrash>> {
    let is_open = |handle: EVT_HANDLE| (handle != 0).then_some(Event(handle));
    // A minute more than needed, as `now` leaves out parts of a second and Windows compares while it reads. `collect` knows
    // exactly which ones are new
    let age = (crate::now() * 1000 - after).max(0) + 60_000;
    // SAFETY: see above
    unsafe {
        let log = wide("Application");
        let which = wide(&format!(
            "*[System[Provider[@Name='Application Error'] and EventID=1000 and TimeCreated[timediff(@SystemTime) <= {age}]]]"
        ));
        let events = is_open(EvtQuery(0, log.as_ptr(), which.as_ptr(), EvtQueryChannelPath))?;
        let system = is_open(EvtCreateRenderContext(0, null(), EvtRenderContextSystem))?;
        let user = is_open(EvtCreateRenderContext(0, null(), EvtRenderContextUser))?;

        let mut found = vec![];
        let (mut event, mut count) = (0, 0);
        while EvtNext(events.0, 1, &mut event, TIMEOUT as u32, 0, &mut count) != 0 {
            let event = Event(event);
            let (Some(times), Some(values)) = (Values::of(&event, &system), Values::of(&event, &user)) else { continue };
            let Some(at) = times.time(EvtSystemTimeCreated as usize) else { continue };
            // The program's name, version and time, the same of the module, the code, the offset, the process and when it was
            // created, and the paths of both
            let [Some(module), Some(code), Some(path)] = [3, 6, 11].map(|i| values.text(i)) else { continue };
            let [Some(offset), Some(process), Some(created)] = [7, 8, 9].map(|i| values.number(i)) else { continue };
            let origin = catch::process_name(process, created).into_bytes();
            found.push(SystemCrash { at, origin, hang: false, record: record(&code, &module, &path, offset).into_bytes() });
        }
        Some(found)
    }
}

/// As [`crate::note`] reads it. For a place in no file, the log has "unknown" as both the file and its path, and as the offset the
/// address itself, which nobody else may see.
fn record(code: &str, module: &str, path: &str, offset: u64) -> String {
    let code = code.trim_start_matches("0x").to_ascii_lowercase();
    let place = if path.contains('\\') { format!("m  {module}\n1 {offset}\n") } else { "-\n".into() };
    format!("windows-event-log {code}\n{place}")
}

/// The values of an event, as Windows lays them out: an array, and behind it the texts that it points to
struct Values {
    memory: Vec<EVT_VARIANT>,
    count: usize,
}

impl Values {
    unsafe fn of(event: &Event, which: &Event) -> Option<Values> {
        let (mut size, mut count) = (0, 0);
        // SAFETY: the first call only asks for the size, and the second gets that much
        unsafe {
            EvtRender(which.0, event.0, EvtRenderEventValues, 0, null_mut(), &mut size, &mut count);
            let mut memory = vec![EVT_VARIANT::default(); (size as usize).div_ceil(size_of::<EVT_VARIANT>())];
            let is_done =
                EvtRender(which.0, event.0, EvtRenderEventValues, size, memory.as_mut_ptr().cast(), &mut size, &mut count) != 0;
            is_done.then_some(Values { memory, count: count as usize })
        }
    }

    fn get(&self, i: usize, kind: EVT_VARIANT_TYPE) -> Option<&EVT_VARIANT> {
        self.memory[..self.count.min(self.memory.len())].get(i).filter(|value| value.Type == kind as u32)
    }

    fn text(&self, i: usize) -> Option<String> {
        let value = self.get(i, EvtVarTypeString)?;
        // SAFETY: a text by its type, which ends in a zero and lies in `memory`
        unsafe {
            let start = value.Anonymous.StringVal;
            let len = (0..).take_while(|&i| *start.add(i) != 0).count();
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(start, len)))
        }
    }

    /// Also one that is written as a hexadecimal text, as the offset is, and on older versions of Windows the others too
    #[allow(non_upper_case_globals)] // Windows' own names
    fn number(&self, i: usize) -> Option<u64> {
        let value = self.memory[..self.count.min(self.memory.len())].get(i)?;
        // SAFETY: numbers by their types
        unsafe {
            match value.Type as EVT_VARIANT_TYPE {
                EvtVarTypeInt32 | EvtVarTypeUInt32 | EvtVarTypeHexInt32 => Some(value.Anonymous.UInt32Val.into()),
                EvtVarTypeInt64 | EvtVarTypeUInt64 | EvtVarTypeHexInt64 => Some(value.Anonymous.UInt64Val),
                _ => u64::from_str_radix(self.text(i)?.trim_start_matches("0x"), 16).ok(),
            }
        }
    }

    /// In milliseconds since 1970
    fn time(&self, i: usize) -> Option<i64> {
        // SAFETY: a time by its type
        let steps = unsafe { self.get(i, EvtVarTypeFileTime)?.Anonymous.FileTimeVal };
        Some((steps.checked_sub(STEPS_TO_1970)? / STEPS_A_MILLISECOND) as i64)
    }
}

/// An exception of .NET that nobody caught, or its cause
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ThrownAt {
    /// The name of its class. Never its message, which often holds the name of a file
    pub name: String,
    /// Where in memory its code is
    pub stack: Vec<u64>,
}

/// For apps whose screens are written in C#
#[cfg_attr(feature = "uniffi", uniffi::export)]
impl SaySo {
    /// [`SaySo::start`] with all that Windows needs.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn start_on_windows(app: App, folder: String) -> Arc<SaySo> {
        SaySo::start(app, folder, Arc::new(Windows))
    }

    /// Notes an exception that ends the app, for the next start. Only for programs built with Native AOT, as other code is in
    /// no file.
    pub fn threw_at(&self, errors: Vec<ThrownAt>) {
        if !catch::is_first() {
            return;
        }
        let mut crash = Crash { source: "dotnet".into(), kind: "exception", ..Default::default() };
        for ThrownAt { name, stack } in errors {
            let mut place = |place| {
                let (id, name, at) = catch::module_at(place)?;
                Some(Place::code(crash.module(&id, &name)?, at))
            };
            let stack = stack.into_iter().map(|at| place(at).unwrap_or(Place::named("", None))).collect();
            crash.errors.push(Mistake { kind: name, stack });
        }
        let now = crate::now();
        let message = self.message(self.origin.clone(), now, crash);
        let _ = self.reports.change(|reports| {
            // .NET ends the program now, which Windows' log tells as well
            reports.crashed(&catch::this_process());
            reports.failed(crate::now_exactly());
            reports.add(message, now, now);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_stays_here() {
        let path = r"C:\Windows\System32\ntdll.dll";
        assert_eq!(record("0xC0000005", "ntdll.dll", path, 4660), "windows-event-log c0000005\nm  ntdll.dll\n1 4660\n");
        assert_eq!(record("c0000005", "unknown", "unknown", 0x7ff6_1234_5678), "windows-event-log c0000005\n-\n");
    }
}
