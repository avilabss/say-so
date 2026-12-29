//! What MetricKit tells of on iPhone, iPad and Mac. It does so on its own thread and whenever it likes, mostly right after the start.
use crate::messages::{Crash, Mistake, Place, kind_of, version};
use crate::{Origin, SaySo, aside};
use std::ffi::{CStr, CString, c_void};
use std::fs;
use std::mem::zeroed;
use std::path::Path;
use std::ptr::{null, null_mut, read_unaligned};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::UNIX_EPOCH;

/// A crash or hang of an earlier start
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Recorded {
    /// In seconds since 1970
    pub at: i64,
    /// Of the app, at that moment
    pub version: String,
    pub build: String,
    pub system_version: String,
    /// The signal's name, or "hang"
    pub what: String,
    /// Starts where it stopped
    pub stack: Vec<Offset>,
}

/// A place in a program file
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Offset {
    /// The file's UUID, with or without dashes. Empty if the place is in none
    pub file: String,
    pub at: u64,
}

/// For apps whose screens are written in Swift
#[cfg_attr(feature = "uniffi", uniffi::export)]
impl SaySo {
    pub fn recorded(self: Arc<Self>, recorded: Recorded) {
        let mut crash = Crash { source: "metrickit".into(), kind: kind_of(&recorded.what), ..Default::default() };
        watch_files();
        let mut place = |place: Offset| {
            let id = place.file.replace('-', "").to_ascii_lowercase();
            let name = name_of(&id).unwrap_or_default();
            Some(Place::code((!id.is_empty()).then(|| crash.module(&id, &name))??, place.at))
        };
        let stack = recorded.stack.into_iter().map(|at| place(at).unwrap_or(Place::named("", None))).collect();
        crash.errors.push(Mistake { kind: recorded.what, stack });
        let origin = Origin {
            version: version(&recorded.version),
            build: version(&recorded.build),
            system_version: recorded.system_version,
        };
        let message = self.message(origin, recorded.at, crash);
        let _ = self.reports.change(|reports| {
            // MetricKit also tells of what happened before the app's data was cleared
            if recorded.at >= reports.seen / 1000 {
                if message.kind != "hang" {
                    // Where there was no stack left to mark it on. The part of a second is lost, and a start is before its crash
                    reports.failed(recorded.at * 1000 + 999);
                }
                reports.add(message, recorded.at);
            }
        });
        // For who chose to always send, as the start has already looked for what is due
        aside(move || self.send_reports());
    }
}

/// An empty file, written when the app crashes. MetricKit says so too, but only a moment after the next start, and without the mark
/// that would have to wait for it whenever people close the app soon.
const MARK: &str = "crashed";
const CAUGHT: [i32; 6] = [libc::SIGABRT, libc::SIGBUS, libc::SIGFPE, libc::SIGILL, libc::SIGSEGV, libc::SIGTRAP];

struct Marked {
    file: CString,
    before: [libc::sigaction; CAUGHT.len()],
}

static MARKED: OnceLock<Marked> = OnceLock::new();

pub fn mark_crashes(folder: &Path) {
    let Ok(file) = CString::new(folder.join(MARK).into_os_string().into_encoded_bytes()) else { return };
    // SAFETY: plain calls, with a handler of the right kind
    unsafe {
        let before = CAUGHT.map(|signal| {
            let mut before = zeroed();
            libc::sigaction(signal, null_mut(), &mut before);
            before
        });
        if MARKED.set(Marked { file, before }).is_err() {
            return; // Once is enough
        }
        let mut action: libc::sigaction = zeroed();
        action.sa_sigaction = crashed as *const () as usize;
        action.sa_flags = libc::SA_ONSTACK;
        for signal in CAUGHT {
            libc::sigaction(signal, &action, null_mut());
        }
        dispatch_async_f(&raw const _dispatch_main_q, null_mut(), give_stack);
    }
}

/// For the main thread, when what crashed it is a full stack. Without another one the system can't call `crashed` there, and
/// calls the crash a SIGILL.
extern "C" fn give_stack(_: *mut c_void) {
    static mut STACK: [u8; libc::MINSIGSTKSZ] = [0; _];
    // SAFETY: only this thread uses it, and only while it handles a signal
    unsafe {
        let mut stack: libc::stack_t = zeroed();
        libc::sigaltstack(null(), &mut stack);
        if stack.ss_flags & libc::SS_DISABLE != 0 {
            stack = libc::stack_t { ss_sp: (&raw mut STACK).cast(), ss_size: libc::MINSIGSTKSZ, ss_flags: 0 };
            libc::sigaltstack(&stack, null_mut());
        }
    }
}

extern "C" fn crashed(signal: i32) {
    let Some(marked) = MARKED.get() else { return };
    // SAFETY: the path ends in a zero, and the calls are allowed in a signal
    unsafe {
        libc::close(libc::open(marked.file.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_CLOEXEC, 0o600));
        // Then all goes on as if this had never been here, for the handler from before and for MetricKit
        for (caught, before) in CAUGHT.iter().zip(&marked.before) {
            libc::sigaction(*caught, before, null_mut());
        }
        // A fault happens again by itself when the instruction is repeated, but `abort` goes on
        if signal == libc::SIGABRT {
            libc::raise(signal);
        }
    }
}

/// When an earlier start crashed, in milliseconds since 1970. Takes the mark away.
pub fn take_mark(folder: &Path) -> Option<i64> {
    let mark = folder.join(MARK);
    let at = fs::metadata(&mark).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    fs::remove_file(mark).ok()?;
    Some(at.as_millis() as i64)
}

/// The UUIDs and paths of the files loaded since [`watch_files`], as MetricKit leaves out the names. Those of the system stay the
/// same until it is updated.
static FILES: Mutex<Vec<(String, String)>> = Mutex::new(vec![]);

/// Has dyld tell of each file that is loaded now or later. To go through its list instead isn't safe, as another thread may just
/// be unloading one.
fn watch_files() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| _dyld_register_func_for_add_image(loaded));
}

extern "C" fn loaded(header: *const u8, _moved_by: isize) {
    // SAFETY: only numbers and pointers, which may be zero
    let mut file: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: dyld keeps the file in memory until this returns
    let (id, is_found) = unsafe { (uuid_of(header), libc::dladdr(header.cast::<c_void>(), &mut file) != 0) };
    let Some(id) = id.filter(|_| is_found && !file.dli_fname.is_null()) else { return };
    // SAFETY: as above
    let path = unsafe { CStr::from_ptr(file.dli_fname) }.to_string_lossy().into_owned();
    if let Ok(mut files) = FILES.lock()
        && !files.iter().any(|(known, _)| *known == id)
    {
        files.push((id, path));
    }
}

fn name_of(id: &str) -> Option<String> {
    FILES.lock().ok()?.iter().find(|(known, _)| known == id).map(|(_, path)| path.clone())
}

/// `header` is null or the start of a loaded 64-bit program file.
unsafe fn uuid_of(header: *const u8) -> Option<String> {
    const HEADER_SIZE: usize = 32;
    const LC_UUID: u32 = 0x1b;
    if header.is_null() {
        return None;
    }
    // SAFETY: as mach-o/loader.h says: the number of commands is the 5th in the header, and each says how long it is
    unsafe {
        let mut command = header.add(HEADER_SIZE);
        for _ in 0..read_unaligned(header.add(16).cast::<u32>()) {
            let [kind, size] = read_unaligned(command.cast::<[u32; 2]>());
            if kind == LC_UUID {
                return Some(read_unaligned(command.add(8).cast::<[u8; 16]>()).map(|byte| format!("{byte:02x}")).concat());
            }
            command = command.add(size as usize);
        }
    }
    None
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    safe fn _dyld_register_func_for_add_image(function: extern "C" fn(*const u8, isize));
}

#[cfg(test)]
mod tests {
    #[test]
    fn loaded_files_have_an_id_and_a_name() {
        super::watch_files();
        let files = super::FILES.lock().unwrap();
        let program = std::env::current_exe().unwrap();
        assert!(files.iter().any(|(id, path)| id.len() == 32 && path.ends_with(program.file_name().unwrap().to_str().unwrap())));
        assert!(files.iter().any(|(_, path)| path.ends_with("libSystem.B.dylib")));
    }
}
