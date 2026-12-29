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
        self.take(recorded, false);
    }

    /// If the system told of no other crash within two seconds. Only then can it be known whose crash it is, and so be sent without a
    /// question after "Always".
    pub fn recorded_alone(self: Arc<Self>, recorded: Recorded) {
        self.take(recorded, true);
    }
}

impl SaySo {
    fn take(self: Arc<Self>, recorded: Recorded, is_alone: bool) {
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
            let is_hang = message.kind == "hang";
            if let Some(choice) = reports.recorded(recorded.at, is_hang, is_alone, &self.this) {
                reports.add(message, recorded.at * 1000, choice);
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

/// Put into the main queue, as the start is mostly on another thread and a stack is only for the thread that asks. MINSIGSTKSZ is
/// 32 KB on all of Apple's systems, and `crashed` only makes a few calls into the system, which has a stack of its own.
///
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
        // Then all goes on as if this had never been here, for the handler from before and for MetricKit. Only for this signal, as
        // someone may have asked for others since
        if let Some((_, before)) = CAUGHT.iter().zip(&marked.before).find(|(caught, _)| **caught == signal) {
            libc::sigaction(signal, before, null_mut());
        }
        // Comes once this returns. A fault would happen again by itself, but not a signal that someone sent, and nothing tells
        // them apart. Apple's record is the same either way: the kind of error, its address and the places
        libc::raise(signal);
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
    /// How another process of this test ends that is started as `how`
    fn ends(how: &str) -> (std::process::ExitStatus, bool) {
        let folder = std::env::temp_dir().join(format!("say-so-test-{}-{how}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut other = std::process::Command::new(std::env::current_exe().unwrap());
        other
            .args(["--exact", "apple::tests::a_crash_goes_on_after_the_mark"])
            .env("SAY_SO_TEST", how)
            .env("SAY_SO_FOLDER", &folder);
        let ended = other.output().unwrap().status;
        let is_marked = super::take_mark(&folder).is_some();
        std::fs::remove_dir_all(folder).unwrap();
        (ended, is_marked)
    }

    #[test]
    fn a_crash_goes_on_after_the_mark() {
        use std::os::unix::process::ExitStatusExt;
        extern "C" fn earlier(_: i32) {
            unsafe { libc::raise(libc::SIGBUS) };
        }
        extern "C" fn later(_: i32) {
            unsafe { libc::_exit(43) }; // As no signal and no shell uses it
        }
        let set = |signal, handler: extern "C" fn(i32)| unsafe { libc::signal(signal, handler as *const () as usize) };
        let Ok(how) = std::env::var("SAY_SO_TEST") else {
            assert_eq!(ends("fault"), (ExitStatusExt::from_raw(libc::SIGSEGV), true));
            assert_eq!(ends("sent"), (ExitStatusExt::from_raw(libc::SIGTRAP), true));
            // What someone else asked for before and after still gets its turn: the first passes it on to the second
            assert_eq!(ends("others"), (ExitStatusExt::from_raw(43 << 8), true));
            return;
        };
        if how == "others" {
            set(libc::SIGSEGV, earlier);
        }
        super::mark_crashes(std::path::Path::new(&std::env::var("SAY_SO_FOLDER").unwrap()));
        set(libc::SIGBUS, later);
        unsafe {
            if how == "sent" {
                libc::kill(libc::getpid(), libc::SIGTRAP);
                std::thread::sleep(std::time::Duration::from_secs(1)); // Another thread may be the one that gets it
            } else {
                std::ptr::without_provenance_mut::<u8>(64).write_volatile(1); // In the first page, which nobody ever gets
            }
        }
    }

    #[test]
    fn loaded_files_have_an_id_and_a_name() {
        super::watch_files();
        let files = super::FILES.lock().unwrap();
        let program = std::env::current_exe().unwrap();
        assert!(files.iter().any(|(id, path)| id.len() == 32 && path.ends_with(program.file_name().unwrap().to_str().unwrap())));
        assert!(files.iter().any(|(_, path)| path.ends_with("libSystem.B.dylib")));
    }
}
