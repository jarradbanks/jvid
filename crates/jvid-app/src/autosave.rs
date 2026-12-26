//! Periodic autosave to sidecar files beside the project, a last save on panic, and finding a
//! newer autosave to offer on open.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jvid_core::history::History;
use jvid_core::model::Project;
use jvid_jobs::{Pool, Priority};

use crate::project_file;

/// The default periodic cadence; the configured interval may override or disable it.
pub const INTERVAL: Duration = Duration::from_secs(60);
/// Autosave versions kept per project; slot 1 is the newest.
pub const KEEP: usize = 3;

/// Where an untitled project autosaves, or `None` without a home dir.
pub fn untitled() -> Option<PathBuf> {
    jvid_paths::data_dir().map(|d| d.join("autosave").join("Untitled.jvid"))
}

/// `<project>.autosave<n>`, `n` in `1..=KEEP`.
pub fn slot(project: &Path, n: usize) -> PathBuf {
    let mut s = project.as_os_str().to_owned();
    s.push(format!(".autosave{n}"));
    PathBuf::from(s)
}

/// Shifts the older versions down a slot, then atomically writes slot 1.
pub fn write(project: &Project, path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    for n in (1..KEEP).rev() {
        let _ = std::fs::rename(slot(path, n), slot(path, n + 1));
    }
    project_file::save(project, &slot(path, 1))
}

/// The newest autosave if it is newer than `path` (or `path` doesn't exist).
pub fn newer(path: &Path) -> Option<PathBuf> {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let auto = slot(path, 1);
    let a = modified(&auto)?;
    modified(path).is_none_or(|p| a > p).then_some(auto)
}

/// Deletes every autosave of `path`.
pub fn clear(path: &Path) {
    for n in 1..=KEEP {
        let _ = std::fs::remove_file(slot(path, n));
    }
}

/// The project as of the last edit and where it autosaves; shared with the panic hook.
type Latest = Arc<Mutex<Option<(Project, PathBuf)>>>;

pub struct Autosave {
    interval: Duration,
    pool: Pool,
    latest: Latest,
    /// Serialises writes between the job and the panic hook.
    writing: Arc<Mutex<()>>,
    /// The history revision last snapshotted into `latest`.
    rev: Option<u64>,
    /// When the oldest unwritten edit was snapshotted.
    pending_since: Option<f64>,
}

impl Default for Autosave {
    fn default() -> Self {
        let latest: Latest = Arc::default();
        let writing = Arc::new(Mutex::new(()));
        let (l, w) = (latest.clone(), writing.clone());
        jvid_log::on_panic(move || {
            // try_lock: the panic may be on the thread already holding either lock.
            let (Ok(_w), Ok(l)) = (w.try_lock(), l.try_lock()) else {
                return;
            };
            if let Some((project, path)) = &*l {
                let _ = write(project, path);
            }
        });
        Self {
            interval: INTERVAL,
            pool: Pool::new(1),
            latest,
            writing,
            rev: None,
            pending_since: None,
        }
    }
}

impl Autosave {
    /// Zero disables periodic writes. Panic recovery snapshots and explicit `flush` remain
    /// available independently of this timer. Changing cadence preserves the oldest edit's
    /// deadline, so continuous edits cannot postpone a shorter interval.
    pub fn set_interval(&mut self, interval: Duration) {
        if self.interval.is_zero() && !interval.is_zero() {
            self.rev = None;
        }
        self.interval = interval;
        if interval.is_zero() {
            self.pending_since = None;
        }
    }

    /// A revision number alone is not an identity across independent project histories.
    pub fn reset_session(&mut self) {
        self.rev = None;
        self.pending_since = None;
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Disarm late panic callbacks and wait out any write already in flight before relaunch.
    pub fn stop(&mut self) {
        self.reset_session();
        drop(self.writing.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Writes `history` to `target` now if it has unsaved edits, before autosave stops
    /// watching it.
    pub fn flush(&mut self, history: &History, target: &Path) {
        if !history.is_dirty() {
            return;
        }
        let _w = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = write(history.project(), target) {
            tracing::warn!("autosave to {} failed: {e}", target.display());
        }
        self.pending_since = None;
    }

    /// Call every frame with the open project's autosave target; `now` in seconds. Returns how
    /// long until the next autosave is due, for a repaint.
    pub fn tick(&mut self, history: &History, target: Option<&Path>, now: f64) -> Option<Duration> {
        let Some(target) = target.filter(|_| history.is_dirty()) else {
            self.rev = None;
            self.pending_since = None;
            *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return None;
        };
        if self.rev != Some(history.rev()) {
            self.rev = Some(history.rev());
            if !self.interval.is_zero() {
                self.pending_since.get_or_insert(now);
            }
            *self.latest.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((history.project().clone(), target.to_owned()));
        }
        if self.interval.is_zero() {
            return None;
        }
        let since = self.pending_since?;
        let left = self.interval.as_secs_f64() - (now - since);
        if left > 0.0 {
            return Some(Duration::from_secs_f64(left));
        }
        self.pending_since = None;
        let (latest, writing) = (self.latest.clone(), self.writing.clone());
        self.pool.submit("autosave", Priority::Preview, move |_| {
            let _w = writing.lock().unwrap_or_else(|e| e.into_inner());
            let snap = latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some((project, path)) = snap
                && let Err(e) = write(&project, &path)
            {
                tracing::warn!("autosave to {} failed: {e}", path.display());
            }
        });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jvid_core::history::Command;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("jvid-autosave-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn keeps_last_versions_and_finds_newer() {
        let d = dir("keep");
        let path = d.join("p.jvid");
        project_file::save(&Project::default(), &path).unwrap();
        assert_eq!(newer(&path), None);
        std::thread::sleep(Duration::from_millis(20));
        let mut h = History::new(Project::default());
        for i in 0..=KEEP {
            h.apply(Command::AddAsset(d.join(format!("{i}.mkv"))))
                .unwrap();
            write(h.project(), &path).unwrap();
        }
        assert_eq!(newer(&path), Some(slot(&path, 1)));
        assert_eq!(&project_file::load(&slot(&path, 1)).unwrap(), h.project());
        assert_eq!(
            project_file::load(&slot(&path, KEEP))
                .unwrap()
                .assets()
                .len(),
            2
        );
        assert!(!slot(&path, KEEP + 1).exists());
        clear(&path);
        assert_eq!(newer(&path), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn tick_writes_once_interval_passes() {
        let d = dir("tick");
        let path = d.join("p.jvid");
        let mut a = Autosave::default();
        let mut h = History::new(Project::default());
        assert_eq!(a.tick(&h, Some(&path), 0.0), None);
        h.apply(Command::AddAsset(d.join("a.mkv"))).unwrap();
        assert!(a.tick(&h, Some(&path), 1.0).is_some());
        assert!(!slot(&path, 1).exists());
        assert_eq!(a.tick(&h, Some(&path), 1.0 + INTERVAL.as_secs_f64()), None);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !slot(&path, 1).exists() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(&project_file::load(&slot(&path, 1)).unwrap(), h.project());
        std::fs::remove_dir_all(&d).unwrap();
    }
    fn idle(a: &Autosave) {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !a.pool.is_idle() {
            assert!(std::time::Instant::now() < until, "autosave did not finish");
            std::thread::yield_now();
        }
    }

    #[test]
    fn configured_cadence_uses_fake_clock_at_15_300_and_zero() {
        for secs in [15, 300, 0] {
            let d = dir(&format!("cadence-{secs}"));
            let path = d.join("p.jvid");
            let mut a = Autosave::default();
            a.set_interval(Duration::from_secs(secs));
            let mut h = History::new(Project::default());
            h.apply(Command::AddAsset(d.join("a.mkv"))).unwrap();
            let due = a.tick(&h, Some(&path), 0.0);
            assert_eq!(due, (secs > 0).then_some(Duration::from_secs(secs)));
            for now in [14.0, 15.0, 60.0, 299.0, 300.0, 600.0] {
                a.tick(&h, Some(&path), now);
                idle(&a);
                let expected = secs > 0 && now >= secs as f64;
                assert_eq!(
                    slot(&path, 1).exists(),
                    expected,
                    "interval {secs} at {now}"
                );
            }
            // Even with periodic writes disabled, the panic hook has the latest snapshot.
            assert_eq!(a.latest.lock().unwrap().as_ref().unwrap().0, *h.project());
            drop(a);
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn continuous_edits_and_shortening_cadence_keep_the_oldest_edit_deadline() {
        let d = dir("continuous");
        let path = d.join("p.jvid");
        let mut a = Autosave::default();
        a.set_interval(Duration::from_secs(300));
        let mut h = History::new(Project::default());
        for now in [0.0, 5.0, 10.0, 14.0] {
            h.apply(Command::AddAsset(d.join(format!("{now}.mkv"))))
                .unwrap();
            a.tick(&h, Some(&path), now);
        }
        a.set_interval(Duration::from_secs(15));
        assert_eq!(a.tick(&h, Some(&path), 14.0), Some(Duration::from_secs(1)));
        assert_eq!(a.tick(&h, Some(&path), 15.0), None);
        idle(&a);
        assert_eq!(project_file::load(&slot(&path, 1)).unwrap(), *h.project());
        assert_eq!(a.tick(&h, Some(&path), 60.0), None);
        assert!(
            !slot(&path, 2).exists(),
            "no redundant write without a new edit"
        );
        drop(a);
        std::fs::remove_dir_all(d).unwrap();
    }
}
