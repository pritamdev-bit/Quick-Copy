//! Bounded copy engine for trusted local NTFS directories.
#[cfg(not(windows))]
compile_error!("QuickCopy requires Windows.");

mod paths;
mod pool;
mod profile;
mod report;
mod transfer;
mod win;

pub use paths::Selection;
pub use profile::Profile;
pub use report::Report;
pub use win::available as available_bytes;

use std::{
    collections::HashMap,
    fs::{self, Metadata},
    hash::{DefaultHasher, Hash, Hasher},
    io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

#[derive(Default)]
struct FreeSpaceCache {
    free: u64,
    checked: Option<Instant>,
}

#[derive(Default)]
pub struct Progress {
    profiling: bool,
    pub profile: Profile,
    cancel: AtomicBool,
    stop: AtomicBool,
    extra_workers: usize,
    reserved: AtomicU64,
    free_space: Mutex<FreeSpaceCache>,
    parent_cache: RwLock<HashMap<PathBuf, win::Id>>,
    transferred: AtomicU64,
    pub committed: AtomicU64,
    pub copied: AtomicU64,
    pub skipped: AtomicU64,
    pub scanned: AtomicU64,
    pub estimated_bytes: AtomicU64,
    pub processed: AtomicU64,
    pub failed: AtomicU64,
    scanning_done: AtomicBool,
    #[cfg(test)]
    cancel_after_transfer: Option<u64>,
    #[cfg(test)]
    cancel_after_verified_chunk: bool,
    #[cfg(test)]
    cancel_after_scan_entry: bool,
}

impl Progress {
    pub fn with_workers(mut self, count: usize) -> io::Result<Self> {
        if !(1..=16).contains(&count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workers must be 1 to 16",
            ));
        }
        self.extra_workers = count - 1;
        Ok(self)
    }

    fn stopping(&self) -> bool {
        self.cancelled() || self.stop.load(Relaxed)
    }
    pub fn scanning(&self) -> bool {
        !self.scanning_done.load(Relaxed)
    }
    pub fn with_profiling(enabled: bool) -> Self {
        Self {
            profiling: enabled,
            ..Self::default()
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    pub fn transferred(&self) -> u64 {
        self.transferred.load(Relaxed)
    }

    fn check(&self) -> io::Result<()> {
        if self.cancelled() {
            Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
        } else if self.stop.load(Relaxed) {
            Err(io::Error::new(io::ErrorKind::Interrupted, "worker stopped"))
        } else {
            Ok(())
        }
    }
}

/// Use a fresh Progress for each job. Fail fast on errors, leaving committed files intact.
pub fn copy(
    source: &Path,
    destination: &Path,
    verify: bool,
    progress: &Progress,
    mut on_skip: impl FnMut(&Path, &str) + Send,
) -> io::Result<()> {
    run(source, destination, verify, progress, |event| {
        if let Event::Skipped(path, reason) = event {
            on_skip(path, reason);
        }
    })
}

/// Events are delivered synchronously. Consumers can stream a bounded report.
pub enum Event<'a> {
    ScanComplete,
    Copied(&'a Path, u64),
    Skipped(&'a Path, &'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Completed,
    Partial,
    Cancelled,
    Failed,
}

impl Progress {
    pub fn status(&self, result: &io::Result<()>) -> Status {
        match result {
            Ok(()) => Status::Completed,
            Err(e) if self.cancelled() && e.kind() == io::ErrorKind::Interrupted => {
                Status::Cancelled
            }
            Err(_) if self.copied.load(Relaxed) > 0 => Status::Partial,
            Err(_) => Status::Failed,
        }
    }
}

// A best-effort drift check, independent of directory enumeration order.
// Keep no per-file manifest in memory. Content verification is separate.
#[derive(Default, PartialEq, Eq)]
struct Inventory {
    entries: u64,
    fingerprint: u64,
}

impl Inventory {
    fn observe(&mut self, path: &Path, meta: &Metadata) {
        let mut hash = DefaultHasher::new();
        path.hash(&mut hash);
        meta.file_attributes().hash(&mut hash);
        if meta.is_file() {
            meta.len().hash(&mut hash);
            meta.last_write_time().hash(&mut hash);
        }
        self.fingerprint ^= hash.finish();
        self.entries += 1;
    }
}

pub fn run(
    source: &Path,
    destination: &Path,
    verify: bool,
    progress: &Progress,
    notify: impl FnMut(Event<'_>) + Send,
) -> io::Result<()> {
    run_checked(source, destination, verify, progress, notify, |_| Ok(()))
}

/// The desktop app requires both selected entries to still exist and match.
pub fn run_selected(
    source: &Selection,
    destination: &Selection,
    verify: bool,
    progress: &Progress,
    notify: impl FnMut(Event<'_>) + Send,
) -> io::Result<()> {
    run_checked(
        source.path(),
        destination.path(),
        verify,
        progress,
        notify,
        |roots| {
            source.check(&roots.source, roots.directory)?;
            destination.check(&roots.destination, true)
        },
    )
}

/// Paste top-level items under an existing trusted folder, keeping each item's
/// name. Scanning and validation of every item finish before the first write.
pub fn run_paste(
    items: &[PathBuf],
    destination: &Path,
    verify: bool,
    progress: &Progress,
    mut notify: impl FnMut(Event<'_>) + Send,
) -> io::Result<()> {
    progress.check()?;
    let plan = paths::validate_paste(items, destination)?;
    let mut timer = profile::Timer::start(progress.profiling);
    let mut inventories = Vec::with_capacity(plan.roots.len());
    for roots in &plan.roots {
        let inventory = walk(roots, progress, |_, meta| {
            if !meta.is_dir() {
                progress.scanned.fetch_add(1, Relaxed);
                progress
                    .estimated_bytes
                    .try_update(Relaxed, Relaxed, |n| n.checked_add(meta.len()))
                    .map_err(|_| io::Error::other("estimated byte total overflow"))?;
                #[cfg(test)]
                if progress.cancel_after_scan_entry {
                    progress.cancel();
                }
            }
            Ok(())
        })?;
        inventories.push(inventory);
    }
    timer.split(&progress.profile.scan);
    progress.check()?;
    progress.scanning_done.store(true, Relaxed);
    notify(Event::ScanComplete);
    progress.check()?;
    let checked = paths::validate_paste(items, destination)?;
    plan.recheck(&checked)?;
    progress.check()?;
    for (roots, planned) in plan.roots.iter().zip(&inventories) {
        paths::create_dirs(&roots.destination, progress)?;
        let actual = pool::copy_tree(roots, progress, verify, &mut notify)?;
        if planned != &actual {
            return Err(io::Error::other(
                "source inventory changed after scanning; review committed files",
            ));
        }
    }
    Ok(())
}

fn run_checked(
    source: &Path,
    destination: &Path,
    verify: bool,
    progress: &Progress,
    mut notify: impl FnMut(Event<'_>) + Send,
    check: impl Fn(&paths::Roots) -> io::Result<()>,
) -> io::Result<()> {
    progress.check()?;
    let roots = paths::validate(source, destination)?;
    check(&roots)?;
    let original = win::id(&roots.source)?;
    let mut timer = profile::Timer::start(progress.profiling);
    let plan = walk(&roots, progress, |_, meta| {
        if !meta.is_dir() {
            progress.scanned.fetch_add(1, Relaxed);
            progress
                .estimated_bytes
                .try_update(Relaxed, Relaxed, |n| n.checked_add(meta.len()))
                .map_err(|_| io::Error::other("estimated byte total overflow"))?;
            #[cfg(test)]
            if progress.cancel_after_scan_entry {
                progress.cancel();
            }
        }
        Ok(())
    })?;
    timer.split(&progress.profile.scan);
    progress.check()?;
    progress.scanning_done.store(true, Relaxed);
    notify(Event::ScanComplete);
    progress.check()?;
    let checked = paths::validate(source, destination)?;
    check(&checked)?;
    if checked.source != roots.source
        || checked.destination != roots.destination
        || checked.directory != roots.directory
        || win::id(&checked.source)? != original
    {
        return Err(io::Error::other("source root changed after scanning"));
    }
    progress.check()?;
    paths::create_dirs(&roots.destination, progress)?;
    let actual = pool::copy_tree(&roots, progress, verify, &mut notify)?;
    if plan != actual {
        return Err(io::Error::other(
            "source inventory changed after scanning; review committed files",
        ));
    }
    Ok(())
}

fn walk(
    roots: &paths::Roots,
    progress: &Progress,
    mut visit: impl FnMut(&Path, &Metadata) -> io::Result<()>,
) -> io::Result<Inventory> {
    let mut inventory = Inventory::default();
    // Keep only the current chain of directories open. Inspect reparse attributes
    // before read_dir, including for non-symlink Windows reparse tags.
    let mut stack = Vec::new();
    let mut single = None;
    if roots.directory {
        stack.push(read_dir(&roots.source)?);
    } else {
        single = Some(roots.source.clone());
    }
    loop {
        progress.check()?;
        let path = if let Some(path) = single.take() {
            path
        } else if let Some(dir) = stack.last_mut() {
            let Some(entry) = dir.next() else {
                stack.pop();
                continue;
            };
            entry?.path()
        } else {
            break;
        };
        let src = path.as_path();
        let name = src
            .file_name()
            .ok_or_else(|| io::Error::other("missing filename"))?;
        paths::validate_name(name)?;
        // Directory enumeration may return stale cached lengths and timestamps.
        let meta = fs::symlink_metadata(src).map_err(|err| {
            io::Error::new(err.kind(), format!("metadata {}: {err}", src.display()))
        })?;
        inventory.observe(src, &meta);
        let descend = meta.is_dir() && paths::unsupported(&meta).is_none();
        if descend {
            if stack.len() >= 256 {
                return Err(io::Error::other("directory depth exceeds 256"));
            }
            paths::check_dir(src)?;
        }
        visit(src, &meta)?;
        if descend {
            progress.check()?;
            stack.push(read_dir(src)?);
        }
    }
    Ok(inventory)
}

fn read_dir(path: &Path) -> io::Result<fs::ReadDir> {
    fs::read_dir(path)
        .map_err(|err| io::Error::new(err.kind(), format!("listing {}: {err}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_cancellation_produces_no_output() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source");
        let dest = dir.path().join("dest");
        fs::create_dir(&source)?;
        fs::write(source.join("a"), b"a")?;
        fs::write(source.join("b"), b"b")?;
        let progress = Progress {
            cancel_after_scan_entry: true,
            ..Progress::default()
        };
        let result = copy(&source, &dest, false, &progress, |_, _| {});
        assert_eq!(progress.status(&result), Status::Cancelled);
        assert_eq!(progress.scanned.load(Relaxed), 1);
        assert!(!dest.exists());
        Ok(())
    }
}
