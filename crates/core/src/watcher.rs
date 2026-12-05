//! Live library updates via inotify: every directory under the library roots is
//! watched, bursts of events are collapsed, and the callback fires once things
//! settle. The callback then runs the normal (incremental) scan + match, so the
//! watcher never has to be exact — it only has to notice that *something* changed.
//!
//! Two threads: one blocks on the inotify fd (no polling), one debounces.
//!
//! Limits: inotify doesn't see changes made by other machines on network mounts
//! (NFS/SMB), and each directory costs one watch (`fs.inotify.max_user_watches`,
//! usually ≥ 65k, often far more).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask, Watches};
use walkdir::WalkDir;

use crate::scanner::{is_excluded_dir, is_sample, is_video};

/// Quiet period before the callback fires.
pub const DEBOUNCE: Duration = Duration::from_secs(3);
/// A continuous stream of events (a big copy) still triggers a sync this often.
pub const MAX_DELAY: Duration = Duration::from_secs(30);
/// Paths passed to the callback (just for display; the scan finds everything).
const MAX_PATHS: usize = 100;

const MASK: WatchMask = WatchMask::CREATE
    .union(WatchMask::CLOSE_WRITE)
    .union(WatchMask::DELETE)
    .union(WatchMask::MOVED_FROM)
    .union(WatchMask::MOVED_TO)
    .union(WatchMask::ONLYDIR);

/// What happened since the last callback.
#[derive(Debug, Default)]
pub struct Changes {
    /// Video files / directories that changed (first `MAX_PATHS`).
    pub paths: Vec<PathBuf>,
    /// Total relevant events (may exceed `paths.len()`).
    pub events: usize,
    /// The kernel queue overflowed: anything may have changed.
    pub overflow: bool,
}

/// Result of setting up the watches.
pub struct Watching {
    /// Folders being watched.
    pub dirs: usize,
    /// Problems worth showing (unmounted folders, walk errors).
    pub warnings: Vec<String>,
    /// Stops the watcher (None if nothing could be watched; no threads run then).
    pub stop: Option<Stopper>,
}

/// Stops a running watcher: both threads exit and every watch is released.
pub struct Stopper {
    flag: Arc<AtomicBool>,
    watches: Watches,
    wake: WatchDescriptor,
}

impl Stopper {
    /// Stop watching and wait for the thread to end.
    pub fn stop(mut self) {
        self.flag.store(true, Ordering::Release);
        // Removing a watch queues an IN_IGNORED event, which wakes the
        // blocked reader so it sees the flag.
        let _ = self.watches.remove(self.wake);
    }
}

/// Start watching `roots` (recursively). `on_change` runs on the debounce thread.
pub fn spawn(
    roots: Vec<PathBuf>,
    follow_symlinks: bool,
    debounce: Duration,
    mut on_change: impl FnMut(Changes) + Send + 'static,
) -> io::Result<Watching> {
    let mut inotify = Inotify::init()?;
    let mut tree = Tree { watches: inotify.watches(), dirs: HashMap::new(), follow_symlinks, warnings: Vec::new() };
    for root in &roots {
        if root.is_dir() {
            tree.add(root);
        } else {
            tree.warnings.push(format!("not watching {}: not a directory", root.display()));
        }
    }
    let warnings = std::mem::take(&mut tree.warnings);
    let Some(wake) = tree.dirs.keys().next().cloned() else {
        return Ok(Watching { dirs: 0, warnings, stop: None });
    };
    let flag = Arc::new(AtomicBool::new(false));
    let watching = Watching {
        dirs: tree.dirs.len(),
        warnings,
        stop: Some(Stopper { flag: Arc::clone(&flag), watches: inotify.watches(), wake }),
    };

    let (tx, rx) = mpsc::channel::<Changes>();
    thread::Builder::new().name("marquee-inotify".into()).spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let read = inotify.read_events_blocking(&mut buf);
            if flag.load(Ordering::Acquire) {
                return; // drops the inotify fd (all watches) and the sender
            }
            let changes = match read {
                Ok(events) => tree.handle(events),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            };
            if (changes.events > 0 || changes.overflow) && tx.send(changes).is_err() {
                return;
            }
        }
    })?;

    thread::Builder::new().name("marquee-watch".into()).spawn(move || {
        while let Ok(mut acc) = rx.recv() {
            let first = Instant::now();
            loop {
                let wait = debounce.min(MAX_DELAY.saturating_sub(first.elapsed()));
                match rx.recv_timeout(wait) {
                    Ok(more) => merge(&mut acc, more),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        on_change(acc);
                        return;
                    }
                }
                if first.elapsed() >= MAX_DELAY {
                    break;
                }
            }
            acc.paths.sort();
            acc.paths.dedup();
            on_change(acc);
        }
    })?;
    Ok(watching)
}

fn merge(acc: &mut Changes, more: Changes) {
    acc.events += more.events;
    acc.overflow |= more.overflow;
    let room = MAX_PATHS.saturating_sub(acc.paths.len());
    acc.paths.extend(more.paths.into_iter().take(room));
}

struct Tree {
    watches: Watches,
    dirs: HashMap<WatchDescriptor, PathBuf>,
    follow_symlinks: bool,
    warnings: Vec<String>,
}

impl Tree {
    /// Watch `dir` and every non-excluded directory below it.
    fn add(&mut self, dir: &Path) {
        let walker = WalkDir::new(dir)
            .follow_links(self.follow_symlinks)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_type().is_dir() || !is_excluded_dir(e.file_name()));
        for entry in walker.flatten() {
            if !entry.file_type().is_dir() {
                continue;
            }
            match self.watches.add(entry.path(), MASK) {
                Ok(wd) => {
                    self.dirs.insert(wd, entry.into_path());
                }
                Err(e) => {
                    let hint = if e.raw_os_error() == Some(28) {
                        " (inotify watch limit reached: raise fs.inotify.max_user_watches)"
                    } else {
                        ""
                    };
                    if self.warnings.len() < 20 {
                        self.warnings.push(format!("not watching {}: {e}{hint}", entry.path().display()));
                    }
                }
            }
        }
    }

    fn handle(&mut self, events: inotify::Events<'_>) -> Changes {
        let mut changes = Changes::default();
        let mut new_dirs = Vec::new();
        for ev in events {
            if ev.mask.contains(EventMask::Q_OVERFLOW) {
                changes.overflow = true;
                continue;
            }
            if ev.mask.contains(EventMask::IGNORED) {
                self.dirs.remove(&ev.wd); // directory deleted / unmounted
                continue;
            }
            let (Some(name), Some(parent)) = (ev.name, self.dirs.get(&ev.wd)) else { continue };
            let path = parent.join(name);
            if !relevant(&path, name, ev.mask) {
                continue;
            }
            if ev.mask.contains(EventMask::ISDIR) && ev.mask.intersects(EventMask::CREATE | EventMask::MOVED_TO) {
                new_dirs.push(path.clone());
            }
            changes.events += 1;
            if changes.paths.len() < MAX_PATHS {
                changes.paths.push(path);
            }
        }
        // A new (or moved-in) folder may already have contents: watch the whole subtree.
        for d in new_dirs {
            self.add(&d);
        }
        changes
    }
}

/// Directory events (outside excluded dirs) and video files (not samples) matter;
/// sidecars, subtitles, partial downloads etc. don't.
fn relevant(path: &Path, name: &OsStr, mask: EventMask) -> bool {
    if mask.contains(EventMask::ISDIR) {
        return !is_excluded_dir(name);
    }
    // CREATE of a file fires before its data is written; CLOSE_WRITE follows when
    // the copy finishes. Both count: the debounce merges them for small files.
    is_video(path) && !is_sample(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn tempdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("marquee-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn wait_for(seen: &Mutex<Vec<Changes>>, n: usize) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if seen.lock().unwrap().len() >= n {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn debounces_and_follows_new_folders() {
        let root = tempdir("tree");
        std::fs::create_dir_all(root.join("Movies/Old (1999)")).unwrap();
        std::fs::create_dir_all(root.join("Movies/Extras")).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let w = spawn(vec![root.join("Movies")], false, Duration::from_millis(200), move |c| s.lock().unwrap().push(c))
            .unwrap();
        assert_eq!(w.dirs, 2, "root + Old, not Extras");

        // Ignored: sidecars, samples, excluded folders.
        std::fs::write(root.join("Movies/Old (1999)/movie.nfo"), "x").unwrap();
        std::fs::write(root.join("Movies/Old (1999)/old-sample.mkv"), "x").unwrap();
        std::fs::write(root.join("Movies/Extras/bonus.mkv"), "x").unwrap();
        thread::sleep(Duration::from_millis(400));
        assert!(seen.lock().unwrap().is_empty());

        // A new folder with a file created right after it: one callback, and the
        // folder is watched from then on.
        let new = root.join("Movies/New (2020)");
        std::fs::create_dir(&new).unwrap();
        std::fs::write(new.join("New (2020).mkv"), "x").unwrap();
        assert!(wait_for(&seen, 1));
        thread::sleep(Duration::from_millis(300));
        assert_eq!(seen.lock().unwrap().len(), 1, "burst collapsed into one callback");
        assert!(seen.lock().unwrap()[0].paths.contains(&new));

        std::fs::rename(new.join("New (2020).mkv"), new.join("Renamed.mkv")).unwrap();
        assert!(wait_for(&seen, 2));
        {
            let seen = seen.lock().unwrap();
            assert!(seen[1].paths.contains(&new.join("Renamed.mkv")), "{:?}", seen[1].paths);
        }

        std::fs::remove_dir_all(&root).unwrap();
        assert!(wait_for(&seen, 3), "deleting a watched folder is a change");
    }

    #[test]
    fn stops() {
        let root = tempdir("stop");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let w =
            spawn(vec![root.clone()], false, Duration::from_millis(100), move |c| s.lock().unwrap().push(c)).unwrap();
        w.stop.expect("watching one folder").stop();
        thread::sleep(Duration::from_millis(100));
        std::fs::write(root.join("after.mkv"), "x").unwrap();
        thread::sleep(Duration::from_millis(400));
        assert!(seen.lock().unwrap().is_empty(), "no callbacks after stop");
        let none = spawn(vec![root.join("missing")], false, Duration::from_millis(100), |_| {}).unwrap();
        assert!(none.stop.is_none() && none.dirs == 0 && !none.warnings.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
