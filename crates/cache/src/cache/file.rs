//! The `file` driver, which keeps each value in its own file, as Laravel's `FileStore` does.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha1::{Digest, Sha1};

use super::store::{Store, add_to_integer};
use crate::error::Result;

/// The latest expiration a file holds, which also marks a value that never expires.
const FOREVER: u64 = 9_999_999_999;

/// The prefix of a lock's key, as Laravel's file locks use.
const LOCK_PREFIX: &str = "file-store-lock:";

/// A store that keeps each value in a file under a directory. It's the `file` driver.
///
/// A key's file is named after the SHA-1 hash of the key, under two levels of directories taken
/// from the hash, such as `7e/24/7e24..`. The file holds the value's expiration, as ten digits of
/// Unix time, followed by the value. Reading an expired value deletes its file. Writes take an
/// exclusive lock on the file, so `add`, `increment`, and the lock operations are atomic across
/// processes that share the directory.
///
/// Locks are files too, in the lock directory. Flushing the store deletes the value directories
/// and leaves the lock directory alone.
pub(crate) struct FileStore {
    directory: PathBuf,
    locks: PathBuf,
    permission: Option<u32>,
}

impl FileStore {
    pub(crate) fn new(directory: PathBuf, locks: PathBuf, permission: Option<u32>) -> Self {
        Self {
            directory,
            locks,
            permission,
        }
    }

    fn path(directory: &Path, key: &str) -> PathBuf {
        let hash = hex::encode(Sha1::digest(key.as_bytes()));
        directory.join(&hash[..2]).join(&hash[2..4]).join(hash)
    }

    fn value_path(&self, key: &str) -> PathBuf {
        Self::path(&self.directory, key)
    }

    fn lock_path(&self, name: &str) -> PathBuf {
        Self::path(&self.locks, &format!("{LOCK_PREFIX}{name}"))
    }

    /// Runs a blocking file operation off the async runtime.
    async fn blocking<T: Send + 'static>(
        &self,
        operation: impl FnOnce(Files) -> io::Result<T> + Send + 'static,
    ) -> Result<T> {
        let files = Files {
            permission: self.permission,
            now: unix_seconds(crate::clock::system_now()),
        };
        Ok(tokio::task::spawn_blocking(move || operation(files)).await??)
    }
}

/// What a blocking operation needs: the file mode and the current time, read on the application's
/// clock before leaving the async context.
#[derive(Clone, Copy)]
struct Files {
    permission: Option<u32>,
    now: u64,
}

/// A value's file, opened and locked.
struct Entry {
    file: File,
    contents: Option<(u64, String)>,
}

impl Files {
    fn expiration(self, ttl: Duration) -> u64 {
        let seconds = ttl.as_secs().saturating_add(u64::from(ttl.subsec_nanos() > 0));
        self.now.saturating_add(seconds).min(FOREVER)
    }

    /// The value and expiration in a file's contents, unless the value has expired or the file
    /// isn't a cache entry.
    fn live(self, contents: &str) -> Option<(u64, String)> {
        let expiration: u64 = contents.get(..10)?.parse().ok()?;
        (self.now < expiration).then(|| (expiration, contents[10..].to_owned()))
    }

    /// Reads a value under a shared lock. An expired value's file is deleted.
    fn read(self, path: &Path) -> io::Result<Option<String>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        file.lock_shared()?;
        let mut contents = String::new();
        let read = file.read_to_string(&mut contents);
        drop(file);
        if read.is_err() {
            return Ok(None);
        }
        if let Some((_, value)) = self.live(&contents) {
            return Ok(Some(value));
        }
        // Delete an expired value under the exclusive lock, unless a writer replaced it meanwhile...
        let entry = self.open(path)?;
        if entry.contents.is_none() {
            entry.discard(path)?;
        }

        Ok(None)
    }

    /// Opens a file for a change, creating it and its directories, under an exclusive lock.
    ///
    /// Another operation may delete the file while this one waits for the lock, so `open` opens
    /// the path again until the file it locked is still the one at the path.
    fn open(self, path: &Path) -> io::Result<Entry> {
        let mut file = loop {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            file.lock()?;
            if still_linked(&file, path)? {
                break file;
            }
        };
        let mut contents = String::new();
        let contents = match file.read_to_string(&mut contents) {
            Ok(_) => self.live(&contents),
            Err(_) => None,
        };

        Ok(Entry { file, contents })
    }

    /// Replaces an open file's contents.
    fn write(self, entry: &mut Entry, expiration: u64, value: &str) -> io::Result<()> {
        entry.file.set_len(0)?;
        entry.file.seek(SeekFrom::Start(0))?;
        entry.file.write_all(format!("{expiration:010}{value}").as_bytes())?;
        #[cfg(unix)]
        if let Some(mode) = self.permission {
            use std::os::unix::fs::PermissionsExt;
            entry.file.set_permissions(fs::Permissions::from_mode(mode))?;
        }

        Ok(())
    }

    fn put(self, path: &Path, value: &str, ttl: Duration) -> io::Result<()> {
        let mut entry = self.open(path)?;
        self.write(&mut entry, self.expiration(ttl), value)
    }

    fn add(self, path: &Path, value: &str, ttl: Duration) -> io::Result<bool> {
        let mut entry = self.open(path)?;
        if entry.contents.is_some() {
            return Ok(false);
        }
        self.write(&mut entry, self.expiration(ttl), value)?;

        Ok(true)
    }

    /// Removes a file under its lock, and says whether it held a live value. `owner` limits the
    /// removal to a file that holds that value.
    fn forget(self, path: &Path, owner: Option<&str>) -> io::Result<bool> {
        if !path.exists() {
            return Ok(false);
        }
        let entry = self.open(path)?;
        let live = entry.contents.is_some();
        if let Some(owner) = owner
            && entry.contents.as_ref().is_some_and(|(_, value)| value != owner)
        {
            return Ok(false);
        }
        entry.discard(path)?;

        Ok(live)
    }

    /// Opens a file for a change that needs a live value, and deletes the file when there's none.
    fn open_live(self, path: &Path) -> io::Result<Option<Entry>> {
        let entry = self.open(path)?;
        if entry.contents.is_some() {
            return Ok(Some(entry));
        }
        entry.discard(path)?;

        Ok(None)
    }
}

impl Entry {
    /// Deletes the file while this entry holds its lock.
    fn discard(self, path: &Path) -> io::Result<()> {
        remove(path)?;
        drop(self.file);

        Ok(())
    }
}

impl Store for FileStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        let path = self.value_path(key);
        self.blocking(move |files| files.read(&path)).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<()> {
        let path = self.value_path(key);
        self.blocking(move |files| files.put(&path, &value, ttl)).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        let path = self.value_path(key);
        self.blocking(move |files| files.add(&path, &value, ttl)).await
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        let path = self.value_path(key);
        let key = key.to_owned();
        self.blocking(move |files| {
            let Some(mut entry) = files.open_live(&path)? else {
                return Ok(Ok(None));
            };
            let (expiration, value) = entry.contents.take().expect("a live entry");
            let value = match add_to_integer(&key, &value, by) {
                Ok(value) => value,
                Err(error) => return Ok(Err(error)),
            };
            files.write(&mut entry, expiration, &value.to_string())?;

            Ok(Ok(Some(value)))
        })
        .await?
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let path = self.value_path(key);
        self.blocking(move |files| files.forget(&path, None)).await
    }

    async fn flush(&self) -> Result<()> {
        let directory = self.directory.clone();
        let locks = self.locks.clone();
        self.blocking(move |_| {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            };
            for entry in entries {
                let path = entry?.path();
                if path.is_dir() && path != locks {
                    remove_directory(&path)?;
                }
            }

            Ok(())
        })
        .await
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> Result<i64> {
        let path = self.value_path(key);
        let key = key.to_owned();
        self.blocking(move |files| {
            let mut entry = files.open(&path)?;
            let (expiration, value) = match entry.contents.take() {
                Some((expiration, value)) => match add_to_integer(&key, &value, by) {
                    Ok(value) => (expiration, value),
                    Err(error) => return Ok(Err(error)),
                },
                None if ttl.is_zero() => {
                    entry.discard(&path)?;
                    return Ok(Ok(by));
                }
                None => (files.expiration(ttl), by),
            };
            files.write(&mut entry, expiration, &value.to_string())?;

            Ok(Ok(value))
        })
        .await?
    }

    async fn compare_and_swap(&self, key: &str, current: Option<&str>, new: String, ttl: Duration) -> Result<bool> {
        let path = self.value_path(key);
        let current = current.map(str::to_owned);
        self.blocking(move |files| {
            let mut entry = files.open(&path)?;
            if entry.contents.as_ref().map(|(_, value)| value) != current.as_ref() {
                if entry.contents.is_none() {
                    entry.discard(&path)?;
                }
                return Ok(false);
            }
            files.write(&mut entry, files.expiration(ttl), &new)?;

            Ok(true)
        })
        .await
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        let path = self.value_path(key);
        self.blocking(move |files| {
            let Some(mut entry) = files.open_live(&path)? else {
                return Ok(false);
            };
            let (_, value) = entry.contents.take().expect("a live entry");
            files.write(&mut entry, files.expiration(ttl), &value)?;

            Ok(true)
        })
        .await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let path = self.lock_path(name);
        let owner = owner.to_owned();
        self.blocking(move |files| files.add(&path, &owner, ttl)).await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let path = self.lock_path(name);
        let owner = owner.to_owned();
        self.blocking(move |files| files.forget(&path, Some(&owner))).await
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        let path = self.lock_path(name);
        self.blocking(move |files| files.forget(&path, None).map(drop)).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let path = self.lock_path(name);
        let owner = owner.to_owned();
        self.blocking(move |files| {
            let Some(mut entry) = files.open_live(&path)? else {
                return Ok(false);
            };
            if entry.contents.as_ref().is_some_and(|(_, value)| *value != owner) {
                return Ok(false);
            }
            files.write(&mut entry, files.expiration(ttl), &owner)?;

            Ok(true)
        })
        .await
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        let path = self.lock_path(name);
        self.blocking(move |files| files.read(&path)).await
    }
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whether an open file is still the file at `path`, rather than one another operation deleted.
#[cfg(unix)]
fn still_linked(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let opened = file.metadata()?;
    match fs::metadata(path) {
        Ok(current) => Ok(opened.dev() == current.dev() && opened.ino() == current.ino()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Other platforms don't delete a file that another handle holds open.
#[cfg(not(unix))]
fn still_linked(_file: &File, _path: &Path) -> io::Result<bool> {
    Ok(true)
}

fn remove_directory(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stored_under_their_hash_as_laravel_does() {
        let path = FileStore::path(Path::new("/cache"), "laravel_cache_user");
        let hash = hex::encode(Sha1::digest(b"laravel_cache_user"));
        assert_eq!(path, Path::new("/cache").join(&hash[..2]).join(&hash[2..4]).join(&hash));
    }

    #[test]
    fn expirations_round_up_to_seconds_and_stop_at_the_largest_one() {
        let files = Files {
            permission: None,
            now: 1_000,
        };
        assert_eq!(files.expiration(Duration::from_millis(1_500)), 1_002);
        assert_eq!(files.expiration(Duration::from_secs(60)), 1_060);
        assert_eq!(files.expiration(Duration::MAX), FOREVER);
        assert_eq!(
            files.live("0000001001\"Taylor\""),
            Some((1_001, "\"Taylor\"".to_owned()))
        );
        assert_eq!(files.live("0000001000\"Taylor\""), None);
        assert_eq!(files.live("garbage"), None);
    }
}
