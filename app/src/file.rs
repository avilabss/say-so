//! What is kept on the device, as a few small files.
use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::marker::PhantomData;
use std::path::PathBuf;
use std::{io, io::Write};

/// Something kept in a file that every window and process of the app may read and change.
pub struct Kept<T> {
    file: PathBuf,
    what: PhantomData<fn() -> T>,
}

impl<T: Default + PartialEq + Clone + Serialize + DeserializeOwned> Kept<T> {
    pub fn new(file: PathBuf) -> Kept<T> {
        Kept { file, what: PhantomData }
    }

    /// As it is now. A file that is missing or broken is like a new installation: then the person is asked again.
    pub fn read(&self) -> T {
        fs::read_to_string(&self.file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    /// For a no that can't be written down, such as on a full disk: then the person is asked again, but no old yes is left.
    pub fn forget(&self) {
        let _ = fs::remove_file(&self.file);
    }

    /// Fails if it can't be written, such as on a full disk.
    pub fn change<R>(&self, change: impl FnOnce(&mut T) -> R) -> io::Result<R> {
        let _alone = lock(self.file.with_extension("lock"))?;
        let before = self.read();
        let mut after = before.clone();
        let result = change(&mut after);
        if after != before {
            // Renamed into place, so that nobody ever finds half a file
            let new = self.file.with_extension("new");
            File::create(&new)?.write_all(&serde_json::to_vec(&after)?)?;
            fs::rename(new, &self.file)?;
        }
        Ok(result)
    }
}

/// Waits for its turn. The turn ends when the result is dropped, or with the process.
pub fn lock(file: PathBuf) -> io::Result<File> {
    let file = File::create(file)?;
    file.lock()?;
    Ok(file)
}
