//! For Windows: which files the places are in, and the filter for faults that nobody handles.
use super::*;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut, read_unaligned};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, WriteFile};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, RtlPcToFileHeader};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Its number, and when it was created: Windows gives the numbers out again.
pub fn process_name(number: u64, created: u64) -> String {
    format!("{number:x}-{created:x}")
}

pub fn this_process() -> String {
    let mut times = [FILETIME::default(); 4];
    let [created, ended, in_system, in_program] = &mut times;
    // SAFETY: fills in the four, and this process may always be asked
    unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, in_system, in_program) };
    process_name(std::process::id().into(), u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// A path as Windows takes it, with a zero at its end
pub type Path0 = Vec<u16>;

pub fn path0(path: PathBuf) -> Option<Path0> {
    Some(path.as_os_str().encode_wide().chain([0]).collect())
}

/// Without the standard library, which allocates to open a file.
pub fn write_file(path: &Path0, text: &[u8]) {
    // SAFETY: the path ends in a zero, the text is as long as it says
    unsafe {
        let file = CreateFileW(path.as_ptr(), GENERIC_WRITE, 0, null(), CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, null_mut());
        WriteFile(file, text.as_ptr(), text.len() as u32, &mut 0, null_mut());
        CloseHandle(file);
    }
}

/// What is in memory there, or 0. Asks the system to copy it, as a damaged pointer would end the process.
pub fn look_at(place: *const u64) -> u64 {
    let mut found = 0_u64;
    // SAFETY: writes into `found` only, and fails if it can't read `place`
    unsafe { ReadProcessMemory(GetCurrentProcess(), place.cast(), (&raw mut found).cast(), size_of::<usize>(), null_mut()) };
    found
}

/// Notes the files that the places are in, and makes the places count from their start.
pub fn find_modules(note: &mut Note, _: &str) {
    let mut found = 0;
    for i in 0..note.count {
        let Some(image) = Image::with(note.places[i]).filter(|_| note.modules[i] == 0 && found < MOST_MODULES as u8) else {
            continue;
        };
        found += 1;
        for j in i..note.count {
            if note.modules[j] == 0 && note.places[j].wrapping_sub(image.start) < image.size {
                note.places[j] -= image.start;
                note.modules[j] = found;
            }
        }
        let _ = note.write_str("m ");
        let _ = image.write_id(note);
        let _ = writeln!(note, " {}", image.name());
    }
}

/// The ID and name of the file that a place is in, and how far from its start.
pub fn module_at(place: u64) -> Option<(String, String, u64)> {
    let image = Image::with(place)?;
    let mut id = String::new();
    let _ = image.write_id(&mut id);
    Some((id, image.name().to_owned(), place - image.start))
}

/// A program file as Windows has loaded it
struct Image {
    start: u64,
    size: u64,
    /// Which PDB belongs to it: "RSDS", its GUID, its age and its path
    pdb: &'static [u8],
}

impl Image {
    fn with(place: u64) -> Option<Image> {
        let mut start = null_mut();
        // SAFETY: takes any number, and asks the table that is there for going back through the calls
        if unsafe { RtlPcToFileHeader(place as *const c_void, &mut start) }.is_null() {
            return None;
        }
        let start = start as u64;
        // SAFETY: Windows has checked the headers and keeps them in memory with the file, and all here is within its size
        let number = |at: u32| unsafe { read_unaligned((start + u64::from(at)) as *const u32) };
        // From here on as in "PE Format" in Microsoft's documentation, with its names. At 0x3c is where the signature is, and
        // the optional header starts 24 bytes behind that
        let optional = number(0x3c) + 24;
        let size = number(optional + 56); // SizeOfImage
        let is_64 = number(optional) & 0xffff == 0x20b; // Magic: PE32+
        let directory = optional + if is_64 { 112 } else { 96 } + 6 * 8; // Data Directories: the 7th, Debug, of 8 bytes each
        let (entries, len) = (number(directory), number(directory + 4));
        // Debug Directory, of 28 bytes each: Type, SizeOfData and AddressOfRawData. Type 2 is CodeView, which names the PDB
        let pdb = (entries..entries.saturating_add(len)).step_by(28).find_map(|entry| {
            let (kind, len, at) = (number(entry + 12), number(entry + 16), number(entry + 20));
            let is_inside = len > 24 && at.checked_add(len).is_some_and(|end| end <= size);
            // SAFETY: inside the file, which stays while its code runs
            (kind == 2 && is_inside)
                .then(|| unsafe { std::slice::from_raw_parts((start + u64::from(at)) as *const u8, len as usize) })
        });
        Some(Image { start, size: size.into(), pdb: pdb.filter(|pdb| pdb.starts_with(b"RSDS")).unwrap_or_default() })
    }

    /// As symbol servers write it: the GUID as it is printed, and the age.
    fn write_id(&self, to: &mut impl Write) -> std::fmt::Result {
        let Some(id) = self.pdb.get(4..24) else { return Ok(()) };
        // The GUID's first three numbers are stored with the lowest byte first
        for i in [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15] {
            write!(to, "{:02x}", id[i])?;
        }
        write!(to, "{:x}", u32::from_le_bytes([id[16], id[17], id[18], id[19]]))
    }

    /// That of its PDB, without the folder. To ask for the file's own could wait for a lock.
    fn name(&self) -> &str {
        let path = self.pdb.get(24..).unwrap_or_default().split(|&byte| byte == 0).next().unwrap_or_default();
        let name = path.rsplit(|&byte| matches!(byte, b'\\' | b'/')).next().unwrap_or_default();
        str::from_utf8(name).map(|name| &name[..name.floor_char_boundary(128)]).unwrap_or_default()
    }
}

pub mod signals {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, SetUnhandledExceptionFilter,
    };

    static BEFORE: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();

    pub fn install() {
        // SAFETY: a filter of the right kind
        let _ = BEFORE.set(unsafe { SetUnhandledExceptionFilter(Some(caught)) });
    }

    unsafe extern "system" fn caught(what: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows passes both, and they stay until this returns
        let (code, context) = unsafe { ((*(*what).ExceptionRecord).ExceptionCode, &*(*what).ContextRecord) };
        note_it("windows-filter", format_args!("{code:08x}"), Some(failed(context)));
        match BEFORE.get() {
            // SAFETY: as Windows would have called it
            Some(Some(before)) => unsafe { before(what) },
            _ => EXCEPTION_CONTINUE_SEARCH,
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn failed(context: &CONTEXT) -> Failed {
        Failed { at: context.Rip, caller: context.Rsp as *const u64 }
    }

    #[cfg(target_arch = "aarch64")]
    fn failed(context: &CONTEXT) -> Failed {
        // SAFETY: the union is the same registers, by name and by number
        Failed { at: context.Pc, caller: unsafe { &context.Anonymous.Anonymous.Lr } }
    }
}
