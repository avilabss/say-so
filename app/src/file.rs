//! What is kept on the device, as a few small files.
use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::io;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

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

    /// As it is now. A file that is missing or broken is like a new installation: then the person is asked again.
    pub fn read(&self) -> T {
        if self.is_outdated.load(Ordering::Relaxed) {
            return T::default();
        }
        fs::read_to_string(&self.file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    /// Fails if it can't be written, such as on a full disk.
    pub fn change<R>(&self, change: impl FnOnce(&mut T) -> R) -> io::Result<R> {
        let (mut change, mut result) = (Some(change), None);
        let once = &mut |kept: &mut T| result = change.take().map(|change| change(kept));
        self.change_any(once, false)?;
        Ok(result.expect("called once"))
    }

    /// For a no. If it can't be written, the file goes, so that no old yes is left and the person is asked again.
    pub fn withdraw(&self, mut change: impl FnMut(&mut T)) -> io::Result<()> {
        self.change_any(&mut change, true)
    }

    /// Not made anew for each kind of change, which would add 5 KB to an app's download.
    fn change_any(&self, change: &mut dyn FnMut(&mut T), or_remove: bool) -> io::Result<()> {
        let alone = lock(self.file.with_extension("lock"));
        let result = alone.as_ref().map_err(|error| error.kind().into()).and_then(|_| {
            let before = self.read();
            let mut after = before.clone();
            change(&mut after);
            if after != before || self.is_outdated.load(Ordering::Relaxed) {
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
}
