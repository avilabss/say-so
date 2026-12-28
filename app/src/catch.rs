//! Notes where the app was when it stopped. Runs while the process is broken, so it neither allocates nor waits for anything:
//! it writes numbers into a buffer that was there all along, and that into a file. The next start makes a report of it.
use crate::Origin;
use crate::messages::{Crash, MOST_MODULES, MOST_PLACES, Mistake, Place};
use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_void};
use std::fmt::Write;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, panic, process, slice};

/// 64 modules at up to 197 bytes, 128 places at up to 25 and the first lines at up to 160 make 16 KB, so nothing is ever cut
const SIZE: usize = 20 << 10;

#[cfg(target_pointer_width = "64")]
type Header = libc::Elf64_Phdr;
#[cfg(target_pointer_width = "32")]
type Header = libc::Elf32_Phdr;

struct Ready {
    file: CString,
    /// The first line of the file
    origin: String,
    /// The loader doesn't tell it for the program itself
    program: CString,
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

/// Notes Rust's panics, and on Linux the faults of all code. Android notes those itself.
pub fn install(folder: &Path, origin: &Origin) {
    let program = std::env::current_exe().ok().and_then(|path| CString::new(path.file_name()?.as_encoded_bytes()).ok());
    let Ok(file) = CString::new(folder.join(format!("crash-{}", process::id())).into_os_string().into_encoded_bytes()) else {
        return;
    };
    if READY.set(Ready { file, origin: origin.text(), program: program.unwrap_or_default() }).is_err() {
        return; // Once is enough
    }
    let others = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        note("panic", None);
        others(info);
    }));
    #[cfg(target_os = "linux")]
    signals::install();
}

/// Where a signal says that it failed
struct Failed {
    at: u64,
    /// Where the processor keeps the place after the last call: that of the caller, if nothing has run since
    caller: *const u64,
}

/// The first one counts: a panic ends in a signal, which says less.
fn note(what: &str, failed: Option<Failed>) {
    let Some(ready) = READY.get().filter(|_| !TAKEN.swap(true, Ordering::AcqRel)) else { return };
    // SAFETY: TAKEN lets only one in
    let note = unsafe { &mut *NOTE.0.get() };
    if let Some(failed) = &failed {
        // Going back through the calls can fail as well, if the stack is damaged. Then this much is there already
        note.places[0] = failed.at;
        note.count = 1;
        note.write(ready, what);
        if note.modules[0] == 0 {
            // A call to a place without code, where there is no way back to look for. Only the last step can be told
            note.places[..2].copy_from_slice(&[failed.at, look_at(failed.caller)]);
            note.count = 2;
            return note.write(ready, what);
        }
    }
    note.count = 0;
    // SAFETY: the lock that the safe version takes may be held by the code that failed
    unsafe { backtrace::trace_unsynchronized(|frame| note.add(frame.ip() as u64, failed.as_ref())) };
    if note.count > 0 {
        note.write(ready, what);
    }
}

/// What is in memory there, or 0. Asks the system to copy it, as a damaged pointer would end the process.
fn look_at(place: *const u64) -> u64 {
    let mut found = 0_u64;
    let to = libc::iovec { iov_base: (&raw mut found).cast(), iov_len: 8 };
    let from = libc::iovec { iov_base: place.cast_mut().cast(), iov_len: 8 };
    // SAFETY: writes into `found` only, and fails if it can't read `place`
    unsafe { libc::process_vm_readv(libc::getpid(), &to, 1, &from, 1, 0) };
    found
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

    fn write(&mut self, ready: &Ready, what: &str) {
        self.len = 0;
        self.modules = [0; _];
        // SAFETY: plain calls that are allowed in a signal
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        let _ = write!(self, "{}\n{what} {now}\n", ready.origin);
        let mut modules = Modules { note: self, program: &ready.program, found: 0 };
        // SAFETY: the callback gets back the pointer given here
        unsafe { libc::dl_iterate_phdr(Some(Modules::each), (&raw mut modules).cast()) };
        for i in 0..self.count {
            let (module, place) = (self.modules[i], self.places[i]);
            let _ = if module == 0 { self.write_str("-\n") } else { writeln!(self, "{module} {place}") };
        }
        // SAFETY: the path ends in a zero, the text is as long as it says
        unsafe {
            let file = libc::open(ready.file.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o600);
            libc::write(file, self.text.as_ptr().cast(), self.len);
            libc::close(file);
        }
    }
}

struct Modules<'a> {
    note: &'a mut Note,
    program: &'a CStr,
    found: u8,
}

impl Modules<'_> {
    /// Called for each file that the program consists of. Notes it if one of the places is in there.
    unsafe extern "C" fn each(info: *mut libc::dl_phdr_info, _: usize, modules: *mut c_void) -> i32 {
        // SAFETY: `note` passes itself, and the loader's table stays while it calls
        let (info, this) = unsafe { (&*info, &mut *modules.cast::<Modules>()) };
        #[allow(clippy::unnecessary_cast)] // 32 bits on old phones
        let base = info.dlpi_addr as u64;
        // SAFETY: as the loader says
        let headers = unsafe { slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
        #[allow(clippy::unnecessary_cast)]
        let part = |header: &Header| (base + header.p_vaddr as u64, header.p_memsz as u64);

        let mut is_used = false;
        for i in 0..this.note.count {
            let at = this.note.places[i];
            let is_here = headers
                .iter()
                .filter(|header| header.p_type == libc::PT_LOAD)
                .map(part)
                .any(|(start, size)| at.wrapping_sub(start) < size);
            if is_here && this.note.modules[i] == 0 && (this.found as usize) < MOST_MODULES {
                this.note.places[i] = at - base; // The file's own address
                this.note.modules[i] = this.found + 1;
                is_used = true;
            }
        }
        if !is_used {
            return 0;
        }
        this.found += 1;
        let _ = this.note.write_str("m ");
        let notes = headers.iter().filter(|header| header.p_type == libc::PT_NOTE).map(part);
        // SAFETY: the loader has mapped them
        let mut ids = notes.map(|(start, size)| build_id(unsafe { slice::from_raw_parts(start as *const u8, size as usize) }));
        for byte in ids.find(|id| !id.is_empty()).unwrap_or_default() {
            let _ = write!(this.note, "{byte:02x}");
        }
        // SAFETY: a text that ends in a zero, or nothing
        let path = if info.dlpi_name.is_null() { c"" } else { unsafe { CStr::from_ptr(info.dlpi_name) } };
        let path = if path.is_empty() { this.program } else { path }.to_bytes();
        let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
        let _ = writeln!(this.note, " {}", str::from_utf8(&name[..name.len().min(128)]).unwrap_or_default());
        0
    }
}

/// Of the notes in an ELF file: each is three numbers (length of the name, length of the content, type), name and content. All are
/// aligned to 4 bytes; those aligned to 8 have contents of that size, which comes to the same.
fn build_id(mut notes: &[u8]) -> &[u8] {
    const GNU_BUILD_ID: usize = 3;
    let number = |notes: &[u8], i: usize| {
        notes.get(i..i + 4).map(|four| u32::from_ne_bytes([four[0], four[1], four[2], four[3]]) as usize)
    };
    while let (Some(name), Some(size), Some(kind)) = (number(notes, 0), number(notes, 4), number(notes, 8)) {
        let start = 12 + name.next_multiple_of(4);
        if kind == GNU_BUILD_ID && notes.get(12..16) == Some(b"GNU\0") {
            return notes.get(start..start + size.min(32)).unwrap_or_default(); // A report takes 32 bytes, usual are 20
        }
        notes = notes.get(start + size.next_multiple_of(4)..).unwrap_or_default();
    }
    &[]
}

#[cfg(target_os = "linux")]
mod signals {
    use super::*;
    use std::mem::{MaybeUninit, zeroed};
    use std::ptr::null_mut;

    const CAUGHT: [(i32, &str); 6] = [
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGTRAP, "SIGTRAP"), // How GLib ends after an error
    ];
    static BEFORE: OnceLock<[libc::sigaction; 6]> = OnceLock::new();

    pub fn install() {
        // SAFETY: plain calls, with a handler of the right kind
        unsafe {
            let mut action: libc::sigaction = zeroed();
            action.sa_sigaction = caught as *const () as usize;
            // On a stack of its own, which Rust gives every thread, as the usual one may be what is full
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            let _ = BEFORE.set(CAUGHT.map(|(signal, _)| {
                let mut before = MaybeUninit::zeroed();
                libc::sigaction(signal, null_mut(), before.as_mut_ptr());
                before.assume_init()
            }));
            for (signal, _) in CAUGHT {
                libc::sigaction(signal, &action, null_mut());
            }
        }
    }

    extern "C" fn caught(signal: i32, info: *mut libc::siginfo_t, context: *mut c_void) {
        let Some(which) = CAUGHT.iter().position(|(known, _)| *known == signal) else { return };
        // SAFETY: the system passes both, and the calls are allowed in a signal
        unsafe {
            if let Some(timer) = limit_time() {
                note(CAUGHT[which].1, failed(context));
                libc::syscall(libc::SYS_timer_delete, timer);
            }
            // Then all goes on as if this had never been here: with the handler from before, or the end of the process
            if let Some(before) = BEFORE.get() {
                libc::sigaction(signal, &before[which], null_mut());
            }
            // A fault happens again by itself when the instruction is repeated. A signal that was sent doesn't
            if (*info).si_code <= 0 || matches!(signal, libc::SIGABRT | libc::SIGTRAP) {
                libc::raise(signal);
            }
        }
    }

    /// The unwinder and the loader's list of files may wait for a lock that the failed code holds. Then this ends the app, after
    /// some hundred times as long as noting takes. With a timer of its own, as the app may use `alarm`, and with SIGKILL, as
    /// it may block all others. None if the system has no timer left; then better no report than an app that hangs. Called
    /// directly, as only the system's part is sure to be allowed in a signal.
    unsafe fn limit_time() -> Option<i32> {
        const SECONDS: libc::time_t = 3;
        let mut timer = 0_i32;
        // SAFETY: the system copies what it is given, and writes the timer's number
        unsafe {
            let mut end: libc::sigevent = zeroed();
            end.sigev_notify = libc::SIGEV_SIGNAL;
            end.sigev_signo = libc::SIGKILL;
            if libc::syscall(libc::SYS_timer_create, libc::CLOCK_MONOTONIC, &end, &mut timer) != 0 {
                return None;
            }
            let mut once: libc::itimerspec = zeroed();
            once.it_value.tv_sec = SECONDS;
            let is_set = libc::syscall(libc::SYS_timer_settime, timer, 0, &once, null_mut::<libc::itimerspec>()) == 0;
            is_set.then_some(timer)
        }
    }

    unsafe fn failed(context: *mut c_void) -> Option<Failed> {
        // SAFETY: with SA_SIGINFO the third argument is this
        let _machine = unsafe { &(*context.cast::<libc::ucontext_t>()).uc_mcontext };
        #[cfg(target_arch = "x86_64")]
        return Some(Failed {
            at: _machine.gregs[libc::REG_RIP as usize] as u64,
            caller: _machine.gregs[libc::REG_RSP as usize] as *const u64,
        });
        #[cfg(target_arch = "aarch64")]
        return Some(Failed { at: _machine.pc, caller: &_machine.regs[30] });
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        return None;
    }
}

/// What earlier processes noted, with the second in which it happened. Takes the files away.
pub fn collect(folder: &Path) -> Vec<(Origin, i64, Crash)> {
    let mut found = vec![];
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        if file.file_name().as_encoded_bytes().starts_with(b"crash-") {
            let text = fs::read_to_string(file.path());
            // One that can't be removed would be reported at every start
            if fs::remove_file(file.path()).is_ok() {
                found.extend(text.ok().and_then(|text| read(&text)));
            }
        }
    }
    found
}

fn read(text: &str) -> Option<(Origin, i64, Crash)> {
    let mut lines = text.lines();
    let origin = Origin::read(lines.next()?)?;
    let (what, when) = lines.next()?.split_once(' ')?;
    let mut crash = match what {
        "panic" => Crash { source: "panic-hook".into(), kind: "panic", ..Default::default() },
        "SIGABRT" => Crash { source: "signal".into(), kind: "abort", ..Default::default() },
        _ => Crash { source: "signal".into(), kind: "fault", ..Default::default() },
    };
    let mut numbers = vec![];
    let mut stack = vec![];
    for line in lines {
        if let Some((id, name)) = line.strip_prefix("m ").and_then(|line| line.split_once(' ')) {
            numbers.push(crash.module(id, name));
        } else {
            let place = line.split_once(' ').and_then(|(module, at)| {
                Some(Place::code((*numbers.get(module.parse::<usize>().ok()?.checked_sub(1)?)?)?, at.parse().ok()?))
            });
            stack.push(place.unwrap_or(Place::named("", None)));
        }
    }
    crash.errors.push(Mistake { kind: what.into(), stack });
    Some((origin, when.parse().ok()?, crash))
}
