//! Crash-safe JSON persistence (JsonStore.cs): a save goes to `<file>.tmp`, onto the disk, and then
//! replaces the file, keeping the previous generation as `<file>.bak`. A file that is missing while
//! its backup exists, or that does not parse, comes back from that backup; a file that does not
//! parse is set aside as `<file>.corrupt-<unix seconds>` first.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{debug, error, warn};

use crate::json;

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    p.into()
}

/// A scanner or the indexer holding a file for a moment passes by itself: three tries, 100 then
/// 200 ms apart, before the error is the caller's.
fn retried<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for attempt in 1.. {
        match op() {
            Err(_) if attempt < 3 => sleep(Duration::from_millis(100 * attempt)),
            done => return done,
        }
    }
    unreachable!()
}

/// Clones share one write lock: every save in the app goes through it, as through 0.8.8's one JsonStore.
#[derive(Default, Clone)]
pub struct JsonStore {
    gate: Arc<Mutex<()>>,
}

impl JsonStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// The file's value; none when there is neither the file nor a usable backup of it.
    pub fn load<T: DeserializeOwned>(&self, path: &Path) -> io::Result<Option<T>> {
        if !path.exists() {
            return Ok(self.recover_missing(path));
        }
        let bytes = retried(|| fs::read(path))?;
        match json::from_slice(&bytes) {
            Ok(value) => Ok(value),
            Err(e) => Ok(self.quarantine_on_corrupt(path, &e)),
        }
    }

    /// A file Optima does not own (one the user picked): one that does not parse is left where it is.
    pub fn read_external<T: DeserializeOwned>(&self, path: &Path) -> io::Result<Option<T>> {
        if !path.exists() {
            return Ok(None);
        }
        match json::from_slice(&fs::read(path)?) {
            Ok(value) => Ok(value),
            Err(e) => {
                warn!(path = %path.display(), error = %e, "not valid JSON");
                Ok(None)
            }
        }
    }

    pub fn save<T: Serialize + ?Sized>(&self, path: &Path, value: &T) -> io::Result<()> {
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = with_suffix(path, ".tmp");
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(&json::to_indented(value))?;
            // Onto the disk before the rename: the rename is journaled and the contents are not.
            file.sync_all()?;
        }
        let backup = with_suffix(path, ".bak");
        retried(|| {
            // File.Replace is these two renames; a process that ends between them leaves the backup
            // and no file, which `load` recovers.
            if path.exists() {
                fs::rename(path, &backup)?;
            }
            fs::rename(&tmp, path)
        })
    }

    /// The backup goes first: left behind, a later read would hand it back as recovered.
    pub fn delete(&self, path: &Path) {
        for p in [with_suffix(path, ".bak"), path.to_path_buf()] {
            if let Err(e) = fs::remove_file(&p)
                && e.kind() != io::ErrorKind::NotFound
            {
                warn!(path = %p.display(), error = %e, "could not delete");
            }
        }
    }

    fn recover_missing<T: DeserializeOwned>(&self, path: &Path) -> Option<T> {
        let backup = with_suffix(path, ".bak");
        let recovered = read_backup(&backup)?;
        if let Err(e) = copy_no_overwrite(&backup, path) {
            debug!(path = %path.display(), error = %e, "could not put the backup back in place");
        }
        warn!(path = %path.display(), "file was missing; recovered from the backup of the previous save");
        Some(recovered)
    }

    /// Set aside, and the previous generation takes its place: every save rotates the backup, so a
    /// silent fall back to defaults would overwrite the last good copy two saves later.
    fn quarantine_on_corrupt<T: DeserializeOwned>(&self, path: &Path, e: &serde_json::Error) -> Option<T> {
        let backup = with_suffix(path, ".bak");
        let recovered = read_backup(&backup);
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Err(q) = fs::rename(path, with_suffix(path, &format!(".corrupt-{unix}"))) {
            warn!(path = %path.display(), error = %q, "could not quarantine corrupt file");
        }
        let Some(recovered) = recovered else {
            error!(code = "settings-corrupt", path = %path.display(), error = %e, "corrupt JSON; renamed aside, using defaults");
            return None;
        };
        if let Err(c) = fs::copy(&backup, path) {
            // The values are in memory and the next save writes them; only the file is late.
            debug!(path = %path.display(), error = %c, "could not put the backup back in place");
        }
        warn!(code = "settings-recovered", path = %path.display(), error = %e, "corrupt JSON; recovered from the backup of the previous save");
        Some(recovered)
    }
}

fn read_backup<T: DeserializeOwned>(backup: &Path) -> Option<T> {
    json::from_slice(&fs::read(backup).ok()?).ok().flatten()
}

fn copy_no_overwrite(from: &Path, to: &Path) -> io::Result<()> {
    let mut target = fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    target.write_all(&fs::read(from)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::models::AppSettings;

    /// A fresh folder under the temp directory, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "optima-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn ign(name: &str) -> AppSettings {
        AppSettings { player_ign: name.into(), ..Default::default() }
    }

    fn loaded(store: &JsonStore, path: &Path) -> Option<String> {
        store.load::<AppSettings>(path).unwrap().map(|s| s.player_ign)
    }

    struct Fixture {
        dir: TempDir,
        store: JsonStore,
    }

    impl Fixture {
        fn new() -> Self {
            Self { dir: TempDir::new("store"), store: JsonStore::new() }
        }
        fn file(&self) -> PathBuf {
            self.dir.0.join("config.json")
        }
        /// The second save creates the backup: it holds the first save's values.
        fn save_twice(&self) {
            self.store.save(&self.file(), &ign("the earlier save")).unwrap();
            self.store.save(&self.file(), &ign("the latest save")).unwrap();
        }
        fn was_set_aside(&self) -> bool {
            fs::read_dir(&self.dir.0)
                .unwrap()
                .any(|e| e.unwrap().file_name().to_string_lossy().starts_with("config.json.corrupt-"))
        }
    }

    #[test]
    fn a_corrupt_file_is_recovered_from_its_backup_before_any_save() {
        let f = Fixture::new();
        f.save_twice();
        fs::write(f.file(), "{ \"playerIgn\": \"cut off in the midd").unwrap();

        assert_eq!(loaded(&f.store, &f.file()).as_deref(), Some("the earlier save"));
        assert!(f.was_set_aside());

        // The recovered values are on disk already: a save now rotates them into the backup.
        f.store.save(&f.file(), &ign("saved after the recovery")).unwrap();
        assert_eq!(loaded(&f.store, &with_suffix(&f.file(), ".bak")).as_deref(), Some("the earlier save"));
        assert_eq!(loaded(&f.store, &f.file()).as_deref(), Some("saved after the recovery"));
    }

    #[test]
    fn a_corrupt_file_with_no_backup_starts_afresh() {
        let f = Fixture::new();
        f.store.save(&f.file(), &ign("the only save")).unwrap();
        fs::write(f.file(), "not json at all").unwrap();

        assert_eq!(loaded(&f.store, &f.file()), None);
        assert!(f.was_set_aside());
        assert!(!f.file().exists());
    }

    #[test]
    fn a_backup_that_is_damaged_too_is_not_trusted() {
        let f = Fixture::new();
        f.save_twice();
        fs::write(f.file(), "not json at all").unwrap();
        fs::write(with_suffix(&f.file(), ".bak"), "nor is this").unwrap();

        assert_eq!(loaded(&f.store, &f.file()), None);
        assert!(f.was_set_aside());
    }

    #[test]
    fn a_file_lost_between_the_two_renames_of_a_save_comes_back_from_its_backup() {
        let f = Fixture::new();
        f.save_twice();
        fs::remove_file(f.file()).unwrap();

        assert_eq!(loaded(&f.store, &f.file()).as_deref(), Some("the earlier save"));
        assert!(f.file().exists());
    }

    #[test]
    fn a_deleted_file_takes_its_backup_with_it() {
        let f = Fixture::new();
        f.save_twice();
        f.store.delete(&f.file());
        assert!(!with_suffix(&f.file(), ".bak").exists());
        assert_eq!(loaded(&f.store, &f.file()), None);

        // The next file under that name is a new one: nothing of the deleted one comes back.
        f.store.save(&f.file(), &ign("a new file")).unwrap();
        fs::write(f.file(), "not json at all").unwrap();
        assert_eq!(loaded(&f.store, &f.file()), None);
    }

    #[test]
    fn a_save_waits_out_a_file_that_is_held_open_for_a_moment() {
        let f = Fixture::new();
        f.store.save(&f.file(), &ign("the earlier save")).unwrap();

        // What a virus scanner does right after a write: the file is open without delete sharing.
        let held = open_unshared(&f.file());
        let release = std::thread::spawn(move || {
            sleep(Duration::from_millis(50));
            drop(held);
        });
        f.store.save(&f.file(), &ign("the latest save")).unwrap();
        release.join().unwrap();

        assert_eq!(loaded(&f.store, &f.file()).as_deref(), Some("the latest save"));
    }

    #[cfg(windows)]
    pub fn open_unshared(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(1 /* FILE_SHARE_READ */).open(path).unwrap()
    }

    #[cfg(not(windows))]
    pub fn open_unshared(path: &Path) -> fs::File {
        fs::File::open(path).unwrap()
    }
}
