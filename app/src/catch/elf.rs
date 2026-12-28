//! For Android and Linux: which files the places are in, and Linux's signals.
use super::*;
use std::ffi::CStr;
use std::slice;

#[cfg(target_pointer_width = "64")]
type Header = libc::Elf64_Phdr;
#[cfg(target_pointer_width = "32")]
type Header = libc::Elf32_Phdr;

pub fn this_process() -> String {
    std::process::id().to_string()
}

/// A path as the system takes it, with a zero at its end
pub type Path0 = CString;

pub fn path0(path: PathBuf) -> Option<Path0> {
    CString::new(path.into_os_string().into_encoded_bytes()).ok()
}

/// Without the standard library, which allocates to open a file.
pub fn write_file(path: &Path0, text: &[u8]) {
    // SAFETY: the path ends in a zero, the text is as long as it says
    unsafe {
        let file = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o600);
        libc::write(file, text.as_ptr().cast(), text.len());
        libc::close(file);
    }
}

/// What is in memory there, or 0. Asks the system to copy it, as a damaged pointer would end the process.
pub fn look_at(place: *const u64) -> u64 {
    let mut found = 0_u64;
    let to = libc::iovec { iov_base: (&raw mut found).cast(), iov_len: 8 };
    let from = libc::iovec { iov_base: place.cast_mut().cast(), iov_len: 8 };
    // SAFETY: writes into `found` only, and fails if it can't read `place`
    unsafe { libc::process_vm_readv(libc::getpid(), &to, 1, &from, 1, 0) };
    found
}

/// Notes the files that the places are in, and makes the places count from their start.
pub fn find_modules(note: &mut Note, program: &str) {
    let mut modules = Modules { note, program, found: 0 };
    // SAFETY: the callback gets back the pointer given here
    unsafe { libc::dl_iterate_phdr(Some(Modules::each), (&raw mut modules).cast()) };
}

struct Modules<'a> {
    note: &'a mut Note,
    /// The loader doesn't tell it for the program itself
    program: &'a str,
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
        let name = path.to_bytes().rsplit(|&byte| byte == b'/').next().unwrap_or_default();
        let name = if name.is_empty() { this.program } else { str::from_utf8(name).unwrap_or_default() };
        let _ = writeln!(this.note, " {}", &name[..name.floor_char_boundary(128)]);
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
pub mod signals {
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
                note_it("signal", format_args!("{}", CAUGHT[which].1), failed(context));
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
