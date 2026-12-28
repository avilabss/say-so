//! What MetricKit tells of on iPhone, iPad and Mac. It does so on its own thread and whenever it likes, mostly right after the start.
use crate::messages::{Crash, Mistake, Place, kind_of, version};
use crate::{Origin, SaySo, aside};
use std::ffi::CStr;
use std::ptr::read_unaligned;
use std::sync::Arc;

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
        let names = names();
        let mut place = |place: Offset| {
            let id = place.file.replace('-', "").to_ascii_lowercase();
            let name = names.iter().find(|(known, _)| *known == id).map_or("", |(_, name)| name);
            Some(Place::code((!id.is_empty()).then(|| crash.module(&id, name))??, place.at))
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

/// The UUIDs and names of the files loaded now, as MetricKit leaves out the names. Those of the system stay the same until it
/// is updated.
fn names() -> Vec<(String, String)> {
    (0.._dyld_image_count())
        .filter_map(|i| {
            let (header, path) = (_dyld_get_image_header(i), _dyld_get_image_name(i));
            // SAFETY: dyld gives null for one that is gone, and an app's own files and the system's are never unloaded
            let path = (!path.is_null()).then(|| unsafe { CStr::from_ptr(path) })?;
            Some((unsafe { uuid_of(header) }?, path.to_string_lossy().into_owned()))
        })
        .collect()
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
    safe fn _dyld_image_count() -> u32;
    safe fn _dyld_get_image_header(index: u32) -> *const u8;
    safe fn _dyld_get_image_name(index: u32) -> *const std::ffi::c_char;
}

#[cfg(test)]
mod tests {
    #[test]
    fn loaded_files_have_an_id_and_a_name() {
        let names = super::names();
        let program = std::env::current_exe().unwrap();
        assert!(names.iter().any(|(id, path)| id.len() == 32 && path.ends_with(program.file_name().unwrap().to_str().unwrap())));
        assert!(names.iter().any(|(_, path)| path.ends_with("libSystem.B.dylib")));
    }
}
