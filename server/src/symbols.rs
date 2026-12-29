//! What each release build knows about its own code: which function and line a position in the shipped program belongs to.
//! Only small tables made from the uploaded files are kept, not the files.
use proguard::{ProguardCache, ProguardMapping, StackFrame};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use symbolic_common::{ByteView, CodeId, DebugId, Name};
use symbolic_debuginfo::{Archive, FileFormat, Object, ObjectKind};
use symbolic_demangle::{Demangle, DemangleOptions};
use symbolic_symcache::{SymCache, SymCacheConverter};
use tempfile::NamedTempFile;

/// About 15 MB for each release on five systems, and a week of backups has them as well. A version that nobody reported anything
/// from in half a year is hardly used any more
const KEEP_UNUSED: Duration = Duration::from_secs(180 * 24 * 60 * 60);

/// No file of source code has as many lines
const NO_LINE: usize = u32::MAX as usize;
/// More functions at one place don't fit into what a report may hold, as each takes over 60 bytes
const MOST_FOUND: usize = 1000;

/// A place in our own code
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub function: String,
    /// As the build machine knew it
    pub file: Option<String>,
    pub line: Option<u32>,
}

pub struct Symbols {
    folder: PathBuf,
}

/// Why an uploaded file is of no use
#[derive(Debug)]
pub enum Useless {
    Broken(String),
    Disk(io::Error),
}

impl From<io::Error> for Useless {
    fn from(error: io::Error) -> Useless {
        Useless::Disk(error)
    }
}

fn broken(error: impl ToString) -> Useless {
    Useless::Broken(error.to_string())
}

impl Symbols {
    pub fn open(folder: PathBuf) -> io::Result<Symbols> {
        fs::create_dir_all(&folder)?;
        // Uploads that a stop of the server cut off
        for file in fs::read_dir(&folder)? {
            let file = file?;
            if file.file_name().to_string_lossy().starts_with(".tmp") {
                fs::remove_file(file.path())?;
            }
        }
        Ok(Symbols { folder })
    }

    /// Where to put an upload while it comes in. It is gone with what this returns.
    pub fn draft(&self) -> io::Result<NamedTempFile> {
        NamedTempFile::new_in(&self.folder)
    }

    /// Makes tables from a file and says for what. They are used for reports of this app only: anyone can send a report that names a
    /// file of another one, whose issues may not be public. An Apple file can hold several processors' programs.
    pub fn add(&self, file: &Path, app: &str, version: &str, build: &str) -> Result<Vec<String>, Useless> {
        let bytes = ByteView::open(file)?;
        if Archive::peek(&bytes) != FileFormat::Unknown {
            let mut added = vec![];
            for object in Archive::parse(&bytes).map_err(broken)?.objects() {
                let object = object.map_err(broken)?;
                let id = id(&object)?;
                self.keep(&program_name(app, &id), |to| {
                    let mut table = SymCacheConverter::new();
                    table.process_object(&object).map_err(broken)?;
                    Ok(table.serialize(to)?)
                })?;
                added.push(format!("{} {id}", object.arch()));
            }
            return Ok(added);
        }
        let mapping = ProguardMapping::new(&bytes);
        if !mapping.is_valid() || !mapping.has_line_info() {
            return Err(broken("neither a program's symbols nor a mapping file of R8 with lines"));
        }
        self.keep(&mapping_name(app, version, build), |to| Ok(ProguardCache::write(&mapping, to)?))?;
        Ok(vec![format!("names of {app} {version}, build {build}")])
    }

    fn keep(&self, name: &str, write: impl FnOnce(&mut BufWriter<&File>) -> Result<(), Useless>) -> Result<(), Useless> {
        let draft = self.draft()?;
        let mut to = BufWriter::new(draft.as_file());
        write(&mut to)?;
        to.flush()?;
        drop(to);
        draft.persist(self.folder.join(name)).map_err(|error| error.error)?;
        Ok(())
    }

    /// Deletes what was neither uploaded nor needed for long.
    pub fn forget_unused(&self, now: SystemTime) -> io::Result<()> {
        for file in fs::read_dir(&self.folder)? {
            let file = file?;
            if now.duration_since(file.metadata()?.modified()?).is_ok_and(|unused| unused > KEEP_UNUSED) {
                fs::remove_file(file.path())?;
            }
        }
        Ok(())
    }

    pub fn has(&self, app: &str, id: &str) -> bool {
        self.folder.join(program_name(app, id)).exists()
    }

    /// The table of one of an app's programs, by its ID. None if its symbols never came.
    pub fn program(&self, app: &str, id: &str) -> Option<Table> {
        Some(Table(self.read(&program_name(app, id))?))
    }

    /// The names that R8 replaced in one build
    pub fn mapping(&self, app: &str, version: &str, build: &str) -> Option<Table> {
        Some(Table(self.read(&mapping_name(app, version, build))?))
    }

    fn read(&self, name: &str) -> Option<ByteView<'static>> {
        let file = self.folder.join(name);
        // Its time says when it was last needed
        let open = || {
            File::options().append(true).open(&file)?.set_modified(SystemTime::now())?;
            ByteView::open(&file)
        };
        match open() {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!("symbols {name}: {error}");
                }
                None
            }
        }
    }
}

pub struct Table(ByteView<'static>);

impl Table {
    /// The function there, after those that the compiler merged into it. Empty if it isn't known.
    pub fn at(&self, position: u64) -> Vec<Found> {
        let Ok(table) = SymCache::parse(&self.0) else { return vec![] };
        let places = table.lookup(position).take(MOST_FOUND).map(|place| Found {
            function: readable(place.function().name_for_demangling()),
            file: place.file().map(|file| file.full_path()),
            line: Some(place.line()).filter(|&line| line > 0),
        });
        places.collect()
    }

    /// The same for a method by the name that R8 gave it, like `a.b.c`
    pub fn method(&self, name: &str, line: Option<u32>) -> Vec<Found> {
        let Ok(table) = ProguardCache::parse(&self.0) else { return vec![] };
        let Some((class, method)) = name.rsplit_once('.') else { return vec![] };
        let line = line.unwrap_or(0) as usize;
        let at = |line| table.remap_frame(&StackFrame::new(class, method, line));
        // Where the file has no lines for a method, or none like this, the line that was asked for comes back. That is the sender's
        // word, and mustn't become public. If the file has one with lines and one without by the same name, only another line is
        // certain
        let is_known = at(line).had_mappings() && !at(NO_LINE).had_mappings();
        let places = at(line).take(MOST_FOUND).map(|place| Found {
            function: place.full_method(),
            file: place.file().map(Into::into),
            line: place.line().filter(|&found| found > 0 && (is_known || found != line)).and_then(|line| line.try_into().ok()),
        });
        places.collect()
    }

    /// The original name of a class
    pub fn class(&self, name: &str) -> Option<String> {
        Some(ProguardCache::parse(&self.0).ok()?.remap_class(name)?.into())
    }
}

/// The same function has the same name on every system. Only the symbols of Windows put "()" behind each.
fn readable(name: Name) -> String {
    let name = name.try_demangle(DemangleOptions::name_only());
    name.strip_suffix("()").unwrap_or(&name).to_owned()
}

/// No part can hold a comma, here and in the next
fn program_name(app: &str, id: &str) -> String {
    format!("{app},{id}")
}

fn mapping_name(app: &str, version: &str, build: &str) -> String {
    format!("{app},{version},{build}")
}

/// Written as apps do in a report's `modules`: docs/messages.md
fn id(object: &Object) -> Result<String, Useless> {
    if !object.has_debug_info() {
        return Err(broken(format!("{} has no line tables", object.kind())));
    }
    let debug: DebugId = object.debug_id();
    let id = match object.file_format() {
        FileFormat::Elf => {
            // Reports count from the file's own start, the tables from where the program begins. They only differ in a program
            // that can't be moved in memory, which nobody builds for the systems we know
            if object.kind() == ObjectKind::Executable && object.load_address() != 0 {
                return Err(broken("a program for a fixed address"));
            }
            object.code_id().map(|id: CodeId| id.to_string())
        }
        FileFormat::MachO => Some(debug.uuid().simple().to_string()),
        FileFormat::Pdb => Some(format!("{}{:x}", debug.uuid().simple(), debug.appendix())),
        other => return Err(broken(format!("a file of the kind {other}"))),
    };
    id.filter(|id| !id.is_empty()).ok_or_else(|| broken("it carries no ID. For ELF, link with --build-id=sha1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_go_half_a_year_after_they_were_last_needed() {
        let folder = tempfile::tempdir().unwrap();
        let symbols = Symbols::open(folder.path().into()).unwrap();
        symbols.add(Path::new("fixtures/example.so"), "example", "1.4.0", "412").unwrap();
        symbols.add(Path::new("fixtures/mapping.txt"), "example", "1.4.0", "412").unwrap();
        let now = SystemTime::now();
        for file in fs::read_dir(folder.path()).unwrap() {
            let file = File::options().append(true).open(file.unwrap().path()).unwrap();
            file.set_modified(now - KEEP_UNUSED * 2).unwrap();
        }
        assert!(symbols.mapping("example", "1.4.0", "412").is_some());
        symbols.forget_unused(now).unwrap();
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
        assert!(symbols.mapping("example", "1.4.0", "412").is_some());
    }

    #[test]
    fn a_file_of_no_use_is_refused_with_a_reason() {
        let folder = tempfile::tempdir().unwrap();
        let symbols = Symbols::open(folder.path().into()).unwrap();
        for file in ["Cargo.toml", "fixtures/example.c"] {
            let refused = symbols.add(Path::new(file), "example", "1.4.0", "412");
            assert!(matches!(refused, Err(Useless::Broken(why)) if why.contains("neither")), "{file}");
        }
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}
