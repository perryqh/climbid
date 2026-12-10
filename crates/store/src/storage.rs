//! What users can put on the server's disk, and how long it stays.
//!
//! - [`Storage`]: refuses new uploads when the disk is nearly full. A full disk
//!   also breaks SQLite writes, sign-in included, so uploads stop well before.
//! - [`Retention`]: deletes opted-in identify photos (`--keep-dir`) and report
//!   photos once they are old enough. Pending suggestions aren't swept: each
//!   account has a cap instead (see `suggestions.rs`), and a crag admin decides them.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Free space below which uploads are refused, by default (`--min-free-mb`).
pub const MIN_FREE_MB: u64 = 2048;
/// Days an opted-in identify photo is kept, by default (`--keep-days`).
pub const KEEP_DAYS: u64 = 90;
/// Days a report's photo is kept once the report is resolved (`--report-photo-days`).
pub const REPORT_PHOTO_DAYS: u64 = 30;
/// How often the retention sweep runs while the server is up.
pub const SWEEP_EVERY: Duration = Duration::from_hours(6);

const DAY_S: u64 = 24 * 3600;

type Probe = Arc<dyn Fn(&Path) -> io::Result<u64> + Send + Sync>;

/// The free-space check uploads make before writing.
#[derive(Clone)]
pub struct Storage {
    min_free: u64,
    probe: Probe,
}

impl Default for Storage {
    /// No check: every upload has room. The server turns it on with `--min-free-mb`.
    fn default() -> Self {
        Self::new(0)
    }
}

impl Storage {
    /// Uploads need `min_free` bytes left on the disk they're written to.
    pub fn new(min_free: u64) -> Self {
        Self {
            min_free,
            probe: Arc::new(free_bytes),
        }
    }

    /// Asks `probe` for the free bytes instead of the file system (tests).
    #[must_use]
    pub fn with_probe(
        mut self,
        probe: impl Fn(&Path) -> io::Result<u64> + Send + Sync + 'static,
    ) -> Self {
        self.probe = Arc::new(probe);
        self
    }

    /// Whether an upload may be written under `dir`. True when the check is off,
    /// and when free space can't be read (logged): refusing every upload over a
    /// failed check would be worse than the disk filling.
    pub fn room(&self, dir: &Path) -> bool {
        if self.min_free == 0 {
            return true;
        }
        match (self.probe)(dir) {
            Ok(free) if free >= self.min_free => true,
            Ok(free) => {
                eprintln!(
                    "storage: {} MB free under {}, less than {} MB: refusing uploads",
                    free >> 20,
                    dir.display(),
                    self.min_free >> 20
                );
                false
            }
            Err(e) => {
                eprintln!(
                    "storage: can't read free space under {}: {e}",
                    dir.display()
                );
                true
            }
        }
    }
}

/// Bytes an unprivileged process may still write on the file system holding
/// `path`, or its nearest existing parent (a folder made on first upload).
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    let at = path
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("."));
    let s = rustix::fs::statvfs(at)?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}

/// How long uploads that aren't reference photos are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// Opted-in identify photos and their consent records. Also the most any
    /// report photo is kept, resolved or not.
    pub keep_days: u64,
    /// A report's photo, counted from when the report was resolved.
    pub report_photo_days: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            keep_days: KEEP_DAYS,
            report_photo_days: REPORT_PHOTO_DAYS,
        }
    }
}

/// What one sweep deleted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Opted-in identify photos (each with its consent record).
    pub kept_photos: usize,
    pub report_photos: usize,
}

impl Retention {
    /// Deletes opted-in identify photos in `keep_dir` (`<id>.jpg` and `<id>.json`,
    /// not the folders under it) last written more than `keep_days` before `now`.
    pub fn sweep_kept(&self, keep_dir: &Path, now: SystemTime) -> io::Result<usize> {
        let cutoff = now
            .checked_sub(Duration::from_secs(self.keep_days.saturating_mul(DAY_S)))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let entries = match std::fs::read_dir(keep_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut photos = 0;
        for entry in entries {
            let entry = entry?;
            let path: PathBuf = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if !matches!(ext, Some("jpg" | "json" | "tmp")) || !entry.file_type()?.is_file() {
                continue;
            }
            if entry.metadata()?.modified()? >= cutoff {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) if ext == Some("jpg") => photos += 1,
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(photos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};

    fn write_aged(path: &Path, age_days: u64, now: SystemTime) {
        std::fs::write(path, b"x").unwrap();
        let t = now - Duration::from_secs(age_days * DAY_S);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(t))
            .unwrap();
    }

    #[test]
    fn uploads_are_refused_below_the_floor_and_allowed_at_it() {
        let s = Storage::new(2 << 30).with_probe(|_| Ok(2 << 30));
        assert!(s.room(Path::new("/srv")), "exactly at the floor is fine");
        let s = Storage::new(2 << 30).with_probe(|_| Ok((2 << 30) - 1));
        assert!(!s.room(Path::new("/srv")));
    }

    #[test]
    fn no_floor_or_an_unreadable_disk_lets_uploads_through() {
        let s = Storage::default().with_probe(|_| Ok(0));
        assert!(s.room(Path::new("/srv")), "check off");
        let s = Storage::new(1 << 30).with_probe(|_| Err(io::Error::other("statvfs failed")));
        assert!(s.room(Path::new("/srv")));
    }

    #[test]
    fn free_space_is_read_from_the_nearest_folder_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let here = free_bytes(dir.path()).unwrap();
        assert!(here > 0);
        let later = dir.path().join("not/made/yet");
        assert!(free_bytes(&later).unwrap() > 0);
        assert!(Storage::new(1).room(&later));
        assert!(!Storage::new(u64::MAX).room(dir.path()));
    }

    #[test]
    fn old_kept_photos_go_and_new_ones_and_subfolders_stay() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let k = dir.path();
        write_aged(&k.join("old.jpg"), 91, now);
        write_aged(&k.join("old.json"), 91, now);
        write_aged(&k.join("new.jpg"), 89, now);
        write_aged(&k.join("new.json"), 89, now);
        write_aged(&k.join("crashed.jpg.tmp"), 91, now);
        write_aged(&k.join("notes.txt"), 400, now);
        std::fs::create_dir(k.join("reports")).unwrap();
        write_aged(&k.join("reports/r1.jpg"), 400, now);
        std::fs::create_dir(k.join("suggestions")).unwrap();
        write_aged(&k.join("suggestions/s1.jpg"), 400, now);

        let swept = Retention::default().sweep_kept(k, now).unwrap();
        assert_eq!(swept, 1);
        let mut left: Vec<String> = std::fs::read_dir(k)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["new.jpg", "new.json", "notes.txt", "reports", "suggestions"]
        );
        assert!(
            k.join("reports/r1.jpg").exists(),
            "reports have their own rule"
        );
        assert!(
            k.join("suggestions/s1.jpg").exists(),
            "pending suggestions stay"
        );
    }

    #[test]
    fn sweeping_a_missing_keep_folder_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = Retention::default();
        assert_eq!(
            r.sweep_kept(&dir.path().join("nope"), SystemTime::now())
                .unwrap(),
            0
        );
    }
}
