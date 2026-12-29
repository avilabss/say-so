//! What is kept on the device, as a few small files.
use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::io;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Something kept in a file that every window and process of the app may read and change.
pub struct Kept<T> {
    file: PathBuf,
    /// Whether the file still says yes after a no, as nothing could be written or removed. Then it counts for nothing here
    is_outdated: AtomicBool,
    what: PhantomData<fn() -> T>,
}

impl<T: Default + PartialEq + Clone + Serialize + DeserializeOwned> Kept<T> {
    pub fn new(file: PathBuf) -> Kept<T> {
        Kept { file, is_outdated: AtomicBool::new(false), what: PhantomData }
    }

    /// As it is now. A file that is missing or broken is like a new installation: then the person is asked again. So is one
    /// that can't be read right now.
    pub fn read(&self) -> T {
        self.try_read().unwrap_or_default()
    }

    /// Fails if there may be something that can't be read right now, such as while a virus scanner has the file on Windows.
    fn try_read(&self) -> io::Result<T> {
        if self.is_outdated() {
            return Ok(T::default());
        }
        match fs::read_to_string(&self.file) {
            Ok(text) => Ok(serde_json::from_str(&text).unwrap_or_default()),
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => Ok(T::default()),
            Err(error) => Err(error),
        }
    }

    /// Whether a no couldn't be written down and what was there before may still be.
    pub fn is_outdated(&self) -> bool {
        self.is_outdated.load(Ordering::Relaxed)
    }

    /// Tries again for so long if it can't be read, such as while another program has the file to itself on Windows.
    pub fn read_within(&self, longest: Duration) -> io::Result<T> {
        let start = Instant::now();
        loop {
            match self.try_read() {
                Err(_) if start.elapsed() < longest => thread::sleep(crate::A_MOMENT),
                result => return result,
            }
        }
    }

    /// Fails if it can't be written, such as on a full disk, or if what is there can't be read and would be lost.
    pub fn change<R>(&self, change: impl FnOnce(&mut T) -> R) -> io::Result<R> {
        let (mut change, mut result) = (Some(change), None);
        let once = &mut |kept: &mut T| result = change.take().map(|change| change(kept));
        self.change_any(once, false)?;
        Ok(result.expect("called once"))
    }

    /// For a no. It replaces what can't be read, which may have an old yes. If it can't be written, the file goes, so that no
    /// old yes is left and the person is asked again.
    pub fn withdraw(&self, mut change: impl FnMut(&mut T)) -> io::Result<()> {
        self.change_any(&mut change, true)
    }

    /// Not made anew for each kind of change, which would add 5 KB to an app's download.
    fn change_any(&self, change: &mut dyn FnMut(&mut T), or_remove: bool) -> io::Result<()> {
        let alone = lock(self.file.with_extension("lock"));
        let result = alone.as_ref().map_err(|error| error.kind().into()).and_then(|_| {
            let read = self.try_read();
            let is_unread = read.is_err();
            let before = if or_remove { read.unwrap_or_default() } else { read? };
            let mut after = before.clone();
            change(&mut after);
            if after != before || is_unread || self.is_outdated() {
                // Renamed into place, so that nobody ever finds half a file
                let new = self.file.with_extension("new");
                fs::write(&new, serde_json::to_string(&after)?)?;
                fs::rename(new, &self.file)?;
                self.is_outdated.store(false, Ordering::Relaxed);
            }
            Ok(())
        });
        if or_remove && result.is_err() {
            self.is_outdated.store(fs::remove_file(&self.file).is_err(), Ordering::Relaxed);
        }
        result
    }
}

/// Waits for its turn. The turn ends when the result is dropped, or with the process.
pub fn lock(file: PathBuf) -> io::Result<File> {
    let file = File::create(file)?;
    file.lock()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blocked for a few times `A_MOMENT`, so that the first try fails and a later one doesn't
    const SOME_TRIES: Duration = Duration::from_millis(20);
    /// So that a slow machine doesn't fail the test
    const NEVER_REACHED: Duration = Duration::from_secs(10);

    #[test]
    fn a_no_counts_even_if_nothing_can_be_written() {
        let folder = std::env::temp_dir().join(format!("say-so-test-{}-file", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let kept = Kept::<bool>::new(folder.join("kept.json"));
        kept.change(|yes| *yes = true).unwrap();

        // Full: nothing new, but the old yes goes
        fs::create_dir(folder.join("kept.new")).unwrap();
        assert!(kept.withdraw(|yes| *yes = false).is_err());
        assert!(!folder.join("kept.json").exists());
        fs::remove_dir(folder.join("kept.new")).unwrap();

        // Out of reach for a while, and then back with the old yes
        kept.change(|yes| *yes = true).unwrap();
        let away = folder.with_extension("away");
        fs::rename(&folder, &away).unwrap();
        assert!(kept.withdraw(|yes| *yes = false).is_err());
        fs::rename(&away, &folder).unwrap();
        assert!(!kept.read());
        kept.withdraw(|yes| *yes = false).unwrap();
        assert!(!Kept::<bool>::new(folder.join("kept.json")).read(), "the second try holds for the next start too");
        kept.change(|yes| *yes = true).unwrap();
        assert!(kept.read(), "a new yes counts");
        fs::remove_dir_all(folder).unwrap();
    }

    /// A link to itself stands for a file that is there but can't be read, for root too.
    #[cfg(unix)]
    #[test]
    fn what_cant_be_read_is_kept_unless_it_is_a_no() {
        let folder = std::env::temp_dir().join(format!("say-so-test-{}-unread", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (file, aside) = (folder.join("kept.json"), folder.join("aside"));
        let kept = Kept::<bool>::new(file.clone());
        kept.change(|yes| *yes = true).unwrap();
        fs::rename(&file, &aside).unwrap();
        std::os::unix::fs::symlink(&file, &file).unwrap();

        assert!(!kept.read());
        assert!(kept.change(|yes| *yes = true).is_err());
        assert!(file.is_symlink(), "nothing replaced it");
        // What blocks it goes away after a moment
        let back = thread::spawn({
            let file = file.clone();
            move || {
                thread::sleep(SOME_TRIES);
                fs::rename(aside, file).unwrap();
            }
        });
        assert!(kept.read_within(NEVER_REACHED).unwrap());
        back.join().unwrap();
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&file, &file).unwrap();
        // To the app, this no looks like what is already there
        kept.withdraw(|yes| *yes = false).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "false");
        fs::remove_dir_all(folder).unwrap();
    }

    /// Held without sharing it, as a backup or a virus scanner may do
    #[cfg(windows)]
    #[test]
    fn a_file_that_another_program_has_is_read_a_moment_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = std::env::temp_dir().join(format!("say-so-test-{}-held", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let kept = Kept::<bool>::new(folder.join("kept.json"));
        kept.change(|yes| *yes = true).unwrap();
        let held = File::options().read(true).share_mode(0).open(folder.join("kept.json")).unwrap();
        assert!(kept.try_read().is_err());
        let let_go = thread::spawn(move || {
            thread::sleep(SOME_TRIES);
            drop(held);
        });
        assert!(kept.read_within(NEVER_REACHED).unwrap());
        let_go.join().unwrap();
        fs::remove_dir_all(folder).unwrap();
    }
}
