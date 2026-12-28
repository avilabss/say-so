//! What MetricKit tells of on iPhone, iPad and Mac. It does so on its own thread and whenever it likes, mostly right after the start.
use crate::messages::{Crash, Mistake, Place, kind_of, version};
use crate::{Origin, SaySo, aside};
use std::ffi::{CStr, c_void};
use std::ptr::read_unaligned;
use std::sync::{Arc, Mutex, Once};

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
        let _ = self.reports.change(|reports| reports.add(message));
        // For who chose to always send, as the start has already looked for what is due
        aside(move || self.send_reports());
    }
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
