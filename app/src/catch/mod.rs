//! Notes where the app was when it stopped. Runs while the process is broken, so it neither allocates nor waits for anything:
//! it writes numbers into a buffer that was there all along, and that into a file. The next start makes a report of it.
#[cfg_attr(windows, path = "pe.rs")]
#[cfg_attr(not(windows), path = "elf.rs")]
mod system;

pub use system::this_process;
#[cfg(windows)]
pub use system::{module_at, process_name};

use crate::messages::{Crash, MOST_MODULES, MOST_PLACES};
use crate::{Origin, note};
use std::cell::UnsafeCell;
#[cfg(not(windows))]
use std::ffi::CString;
use std::ffi::c_void;
use std::fmt::{Arguments, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, panic};
use system::{Path0, find_modules, look_at, path0, write_file};

/// 64 modules at up to 197 bytes, 128 places at up to 25 and the first lines at up to 160 make 16 KB, so nothing is ever cut
const SIZE: usize = 20 << 10;

struct Ready {
    file: Path0,
    /// The first line of the file
    origin: String,
    /// The name of the program's own file
    program: String,
}

struct Note {
    text: [u8; SIZE],
    len: usize,
    places: [u64; MOST_PLACES],
    /// The module that each place is in, counted from 1. All zeros at first, so that the program's file needn't hold this buffer
    modules: [u8; MOST_PLACES],
    count: usize,
}

struct Shared(UnsafeCell<Note>);
// SAFETY: only who sets TAKEN touches it, and that is never undone
unsafe impl Sync for Shared {}

static NOTE: Shared = Shared(UnsafeCell::new(Note { text: [0; SIZE], len: 0, places: [0; _], modules: [0; _], count: 0 }));
static TAKEN: AtomicBool = AtomicBool::new(false);
static READY: OnceLock<Ready> = OnceLock::new();

impl Write for Note {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let part = self.text.get_mut(self.len..self.len + text.len()).ok_or(std::fmt::Error)?;
        part.copy_from_slice(text.as_bytes());
        self.len += text.len();
        Ok(())
    }
}

/// Notes Rust's panics, and on Linux and Windows the faults of all code. Android notes those itself.
pub fn install(folder: &Path, origin: String) {
    let program = std::env::current_exe().ok().and_then(|path| Some(path.file_name()?.to_str()?.to_owned()));
    let Some(file) = path0(folder.join(format!("crash-{}", this_process()))) else { return };
    if READY.set(Ready { file, origin, program: program.unwrap_or_default() }).is_err() {
        return; // Once is enough
    }
    let others = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        note_it("panic-hook", format_args!("panic"), None);
        others(info);
    }));
    #[cfg(any(target_os = "linux", windows))]
    system::signals::install();
}

/// Where the system says that it failed
struct Failed {
    at: u64,
    /// Where the processor keeps the place after the last call: that of the caller, if nothing has run since
    caller: *const u64,
}

/// Whether nothing was noted yet. The first one counts: a panic ends in a signal, which says less.
pub fn is_first() -> bool {
    !TAKEN.swap(true, Ordering::AcqRel)
}

fn note_it(source: &str, what: Arguments, failed: Option<Failed>) {
    let Some(ready) = READY.get().filter(|_| is_first()) else { return };
    // SAFETY: `is_first` lets only one in
    let note = unsafe { &mut *NOTE.0.get() };
    if let Some(failed) = &failed {
        // Going back through the calls can fail as well, if the stack is damaged. Then this much is there already
        note.places[0] = failed.at;
        note.count = 1;
        note.write(ready, source, what);
        if note.modules[0] == 0 {
            // A call to a place without code, where there is no way back to look for. Only the last step can be told
            note.places[..2].copy_from_slice(&[failed.at, look_at(failed.caller)]);
            note.count = 2;
            return note.write(ready, source, what);
        }
    }
    note.count = 0;
    // SAFETY: the lock that the safe version takes may be held by the code that failed
    unsafe { backtrace::trace_unsynchronized(|frame| note.add(frame.ip() as u64, failed.as_ref())) };
    if note.count > 0 {
        note.write(ready, source, what);
    }
}

impl Note {
    /// In a signal, the calls until the one that failed are those of this file. False when there is no more to come.
    fn add(&mut self, at: u64, failed: Option<&Failed>) -> bool {
        if self.count == 0 && failed.is_some_and(|failed| at != failed.at) {
            return true;
        }
        if at == 0 {
            return false; // Nobody called the first function
        }
        self.places[self.count] = at;
        self.count += 1;
        self.count < MOST_PLACES
    }

    fn write(&mut self, ready: &Ready, source: &str, what: Arguments) {
        self.len = 0;
        self.modules = [0; _];
        let _ = write!(self, "{}\n{}\n{source} {what}\n", ready.origin, crate::now_exactly());
        find_modules(self, &ready.program);
        for i in 0..self.count {
            let (module, place) = (self.modules[i], self.places[i]);
            let _ = if module == 0 { self.write_str("-\n") } else { writeln!(self, "{module} {place}") };
        }
        write_file(&ready.file, &self.text[..self.len]);
    }
}

/// What an earlier process noted
pub struct Noted {
    /// Its number, or the name of the file if it had none
    pub start: String,
    pub origin: Origin,
    /// In milliseconds since 1970
    pub at: i64,
    pub crash: Crash,
}

/// The files of earlier processes, each with what it says. None if that is no note. One that can't be opened isn't there, for the
/// next start to try.
pub fn notes(folder: &Path) -> Vec<(PathBuf, Option<Noted>)> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .filter_map(|file| {
            let name = file.file_name().into_string().ok().filter(|name| name.starts_with("crash-"))?;
            let text = fs::read(file.path()).ok()?;
            Some((file.path(), read(name, &String::from_utf8_lossy(&text))))
        })
        .collect()
}

fn read(file: String, text: &str) -> Option<Noted> {
    let mut lines = text.lines();
    let (origin, start) = Origin::read(lines.next()?)?;
    let at = lines.next()?.parse::<i64>().ok()?;
    // Before the first release these were seconds, which for milliseconds would be a day in 1970
    let at = if at < 100_000_000_000 { at * 1000 } else { at };
    Some(Noted { start: if start.is_empty() { file } else { start.into() }, origin, at, crash: note::read(lines)? })
}
