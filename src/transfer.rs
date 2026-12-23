use crate::{Progress, paths, win};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{OnceLock, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_LOCK_VIOLATION, ERROR_REQUEST_ABORTED,
        ERROR_SHARING_VIOLATION,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_SHARE_READ},
};

const RESERVE: u64 = 1024 * 1024 * 1024;
/// Refresh the cached free-space reading at least this often. The 1 GiB
/// reserve plus the margin below covers space consumed between refreshes.
const FREE_SPACE_REFRESH: Duration = Duration::from_millis(100);
const FREE_SPACE_MARGIN: u64 = 2 * 1024 * 1024 * 1024;

fn validated_dir_id(progress: &Progress, path: &Path) -> io::Result<win::Id> {
    if let Some(id) = progress
        .parent_cache
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(path)
        .copied()
    {
        paths::check_dir_id(path, id)?;
        Ok(id)
    } else {
        let id = paths::check_dir(path)?;
        progress
            .parent_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_owned(), id);
        Ok(id)
    }
}

/// Return the cached destination-directory ID without rechecking it. The
/// caller must still call `check_dir_id` before staging and before commit;
/// this only avoids a third directory open at the start of every file.
fn cached_dir_id(progress: &Progress, path: &Path) -> io::Result<win::Id> {
    if let Some(id) = progress
        .parent_cache
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(path)
        .copied()
    {
        Ok(id)
    } else {
        let id = paths::check_dir(path)?;
        progress
            .parent_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_owned(), id);
        Ok(id)
    }
}

// Charge every in-flight file in full. This deliberately overestimates when
// Windows has already allocated some of its data on the destination volume.
struct Reservation<'a>(&'a Progress, u64);

impl<'a> Reservation<'a> {
    fn acquire(job: &'a Progress, dir: &Path, bytes: u64) -> io::Result<Self> {
        let mut current = job.reserved.load(Relaxed);
        loop {
            let needed = current
                .checked_add(bytes)
                .ok_or_else(|| io::Error::other("byte count overflow"))?;
            let free = {
                let mut cache = job
                    .free_space
                    .lock()
                    .map_err(|_| io::Error::other("reservation failed"))?;
                let now = Instant::now();
                let stale = cache.checked.is_none_or(|checked| {
                    now.saturating_duration_since(checked) >= FREE_SPACE_REFRESH
                });
                let near_reserve =
                    cache.free.saturating_sub(RESERVE).saturating_sub(needed) < FREE_SPACE_MARGIN;
                if stale || near_reserve {
                    cache.free = win::available(dir)?;
                    cache.checked = Some(now);
                }
                cache.free
            };
            if free
                .checked_sub(RESERVE)
                .is_none_or(|available| available < needed)
            {
                return Err(io::Error::other(
                    "insufficient disk space (1 GiB reserve including active transfers)",
                ));
            }
            match job
                .reserved
                .compare_exchange_weak(current, needed, Relaxed, Relaxed)
            {
                Ok(_) => return Ok(Self(job, bytes)),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.0.reserved.fetch_sub(self.1, Relaxed);
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Copied(u64),
    Skipped(&'static str),
}

fn digest(path: &Path, stream: &OsStr, progress: &Progress) -> io::Result<[u8; 32]> {
    let mut name = path.as_os_str().to_owned();
    name.push(stream);
    let mut file = File::open(name)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        progress.check()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hash.finalize().into());
        }
        hash.update(&buf[..n]);
        #[cfg(test)]
        if progress.cancel_after_verified_chunk {
            progress.cancel();
        }
    }
}

fn conflict(target: &Path) -> io::Result<bool> {
    match win::attributes(target)? {
        None => Ok(false),
        Some(flags)
            if flags & FILE_ATTRIBUTE_DIRECTORY == 0
                && paths::unsupported_flags(flags).is_none() =>
        {
            Ok(true)
        }
        Some(_) => Err(io::Error::other(format!(
            "incompatible destination: {}",
            target.display()
        ))),
    }
}

fn temp_name(dir: &Path) -> io::Result<PathBuf> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    Ok(dir.join(format!(".qc-{:032x}.fcpart", u128::from_le_bytes(random))))
}

fn open_temp_verified(
    path: &Path,
    created: &OnceLock<win::Id>,
) -> io::Result<(File, win::FileInfo)> {
    let file = win::open_for_rename(path)?;
    let info = win::file_info(&file)?;
    if created.get() != Some(&info.id) {
        return Err(io::Error::other(
            "cannot establish temporary file ownership",
        ));
    }
    Ok((file, info))
}

fn cleanup(temp: &Path, created: &OnceLock<win::Id>, parent_id: win::Id) -> io::Result<()> {
    if paths::check_dir_id(temp.parent().unwrap(), parent_id).is_err() {
        return Err(io::Error::other("staging directory changed"));
    }
    if paths::lookup(temp)?.is_some() {
        let _ = open_temp_verified(temp, created)?;
        fs::remove_file(temp)?;
    }
    Ok(())
}

pub fn file(src: &Path, target: &Path, verify: bool, progress: &Progress) -> io::Result<Outcome> {
    transfer(src, target, verify, progress, temp_name, |_| Ok(()))
}

// Private seams for forcing name collisions and changes just before commit.
fn transfer(
    src: &Path,
    target: &Path,
    verify: bool,
    progress: &Progress,
    mut next_name: impl FnMut(&Path) -> io::Result<PathBuf>,
    staged: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<Outcome> {
    let mut timer = crate::profile::Timer::start(progress.profiling);
    let profile = &progress.profile;
    progress.check()?;
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("missing parent"))?;
    let parent_id = cached_dir_id(progress, parent)?;
    let _ = validated_dir_id(
        progress,
        src.parent()
            .ok_or_else(|| io::Error::other("missing source parent"))?,
    )?;
    if let Some(reason) = paths::unsupported_path(src)? {
        return Ok(Outcome::Skipped(reason));
    }
    if conflict(target)? {
        return Ok(Outcome::Skipped("already exists"));
    }

    timer.split(&profile.paths);
    // Keep ordinary writers and renames out while checking and copying the source.
    let guard = match OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(src)
    {
        Err(e)
            if matches!(
                e.raw_os_error().map(|n| n as u32),
                Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
            ) =>
        {
            return Ok(Outcome::Skipped("locked"));
        }
        result => result?,
    };
    let before = win::file_info(&guard)?;
    let source_id = before.id;
    timer.split(&profile.source);
    let streams = win::streams_handle(&guard, progress)?;
    let bytes = streams
        .iter()
        .try_fold(0u64, |total, (_, n)| total.checked_add(*n))
        .ok_or_else(|| io::Error::other("stream lengths overflow"))?;
    let _reservation = Reservation::acquire(progress, parent, bytes)?;

    timer.split(&profile.streams);
    for _ in 0..4 {
        let temp = next_name(parent)?;
        let created = OnceLock::new();
        paths::check_dir_id(parent, parent_id)?;
        progress.check()?;
        timer.split(&profile.staging);
        let result = match win::copy(src, &temp, progress, &created) {
            Err(e)
                if progress.stopping()
                    && e.raw_os_error() == Some(ERROR_REQUEST_ABORTED as i32) =>
            {
                progress.check()
            }
            other => other,
        };
        timer.split(&profile.copy);
        if let Err(e) = &result
            && matches!(
                e.raw_os_error().map(|n| n as u32),
                Some(ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS)
            )
            && created.get().is_none()
        {
            continue;
        }
        let result = result.and_then(|()| {
            // Some empty files can finish without a progress callback.
            if created.get().is_none() {
                let _ = created.set(win::id(&temp)?);
            }
            progress.check()?;
            staged(&temp)?;
            let (temp_file, temp_info) = open_temp_verified(&temp, &created)?;
            if temp_info.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
                || paths::unsupported_flags(temp_info.attributes).is_some()
                || temp_info.len != before.len
            {
                return Err(io::Error::other("unexpected staged file"));
            }
            if verify {
                timer.split(&profile.recheck);
                if streams != win::streams_handle(&temp_file, progress)? {
                    return Err(io::Error::other("stream names or lengths differ"));
                }
                for (stream, _) in &streams {
                    if digest(src, stream, progress)? != digest(&temp, stream, progress)? {
                        return Err(io::Error::other(format!(
                            "verification failed for stream {stream:?}"
                        )));
                    }
                }
                timer.split(&profile.verify);
            }
            let after = win::file_info(&guard)?;
            if source_id != win::id(src)?
                || before.len != after.len
                || before.modified != after.modified
            {
                return Err(io::Error::other("source changed during copy"));
            }
            paths::check_dir_id(parent, parent_id)?;
            let _ = open_temp_verified(&temp, &created)?;
            progress.check()?;
            timer.split(&profile.recheck);
            let result = win::commit_handle(&temp_file, target);
            timer.split(&profile.commit);
            match result {
                Ok(()) => Ok(Outcome::Copied(bytes)),
                Err(e)
                    if matches!(
                        e.raw_os_error().map(|n| n as u32),
                        Some(ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS)
                    ) && conflict(target)? =>
                {
                    Ok(Outcome::Skipped("appeared during copy"))
                }
                Err(e) => Err(e),
            }
        });
        if !matches!(result, Ok(Outcome::Copied(_)))
            && let Err(err) = cleanup(&temp, &created, parent_id)
        {
            let reason = match &result {
                Err(e) => e.to_string(),
                _ => "destination conflict".to_owned(),
            };
            return Err(io::Error::other(format!(
                "{reason}; check leftover {}: {err}",
                temp.display()
            )));
        }
        return result;
    }
    Err(io::Error::other(
        "temporary name collisions; no file replaced",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> io::Result<(tempfile::TempDir, PathBuf, PathBuf)> {
        let root = tempfile::tempdir()?;
        let src = root.path().join("source");
        let target = root.path().join("output");
        fs::write(&src, b"source")?;
        Ok((root, src, target))
    }

    fn assert_clean(root: &Path) -> io::Result<()> {
        assert_eq!(fs::read(root.join("source"))?, b"source");
        for item in fs::read_dir(root)? {
            assert_ne!(item?.path().extension(), Some(OsStr::new("fcpart")));
        }
        Ok(())
    }

    #[test]
    fn late_file_is_never_overwritten() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let outcome = transfer(
            &src,
            &target,
            false,
            &Progress::default(),
            temp_name,
            |_| fs::write(&target, b"competing"),
        )?;
        assert_eq!(outcome, Outcome::Skipped("appeared during copy"));
        assert_eq!(fs::read(&target)?, b"competing");
        assert_clean(root.path())
    }

    #[test]
    fn failed_move_cleans_up_and_preserves_directory() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        assert!(
            transfer(
                &src,
                &target,
                false,
                &Progress::default(),
                temp_name,
                |_| fs::create_dir(&target)
            )
            .is_err()
        );
        assert!(target.is_dir());
        assert_clean(root.path())
    }

    #[test]
    fn temp_collision_retries_without_cleanup_of_foreign_file() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let other = root.path().join(".qc-existing.fcpart");
        fs::write(&other, b"keep")?;
        let mut first = Some(other.clone());
        let result = transfer(
            &src,
            &target,
            true,
            &Progress::default(),
            |dir| first.take().map_or_else(|| temp_name(dir), Ok),
            |_| Ok(()),
        )?;
        assert_eq!(result, Outcome::Copied(6));
        assert_eq!(fs::read(other)?, b"keep");
        assert_eq!(fs::read(target)?, b"source");
        Ok(())
    }

    #[test]
    fn verification_rejects_same_size_corruption() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let err = transfer(
            &src,
            &target,
            true,
            &Progress::default(),
            temp_name,
            |temp| fs::write(temp, b"broken"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("verification failed"), "{err}");
        assert!(!target.exists());
        assert_clean(root.path())
    }

    #[test]
    fn cancellation_before_move_cleans_up() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let job = Progress::default();
        let err = transfer(&src, &target, false, &job, temp_name, |_| {
            job.cancel();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!target.exists());
        assert_clean(root.path())
    }

    #[test]
    fn native_cancellation_thresholds_never_publish() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let data = vec![0x5a; 8 * 1024 * 1024];
        fs::write(&src, &data)?;
        for percent in [1, 50, 99] {
            let threshold = data.len() as u64 * percent / 100;
            let job = Progress {
                cancel_after_transfer: Some(threshold),
                ..Progress::default()
            };
            let err = file(&src, &target, false, &job).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{err}");
            assert!(job.transferred() >= threshold);
            assert_eq!(fs::read_dir(root.path())?.count(), 1);
            assert_eq!(fs::read(&src)?, data);
        }
        Ok(())
    }

    #[test]
    fn cancellation_during_digest_discards_staged_file() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let job = Progress {
            cancel_after_verified_chunk: true,
            ..Progress::default()
        };
        let err = file(&src, &target, true, &job).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!target.exists());
        assert_clean(root.path())
    }

    #[test]
    fn injected_precommit_io_errors_keep_original_error_and_source() -> io::Result<()> {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_DEVICE_NOT_CONNECTED, ERROR_DISK_FULL,
        };
        let (root, src, target) = fixture()?;
        for code in [
            ERROR_DISK_FULL,
            ERROR_ACCESS_DENIED,
            ERROR_DEVICE_NOT_CONNECTED,
        ] {
            let err = transfer(
                &src,
                &target,
                false,
                &Progress::default(),
                temp_name,
                |_| Err(io::Error::from_raw_os_error(code as i32)),
            )
            .unwrap_err();
            assert_eq!(err.raw_os_error(), Some(code as i32));
            assert!(!target.exists());
            assert_clean(root.path())?;
        }
        Ok(())
    }

    #[test]
    fn replacement_at_temp_path_is_neither_committed_nor_removed() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let temp = root.path().join(".qc-reused.fcpart");
        let err = transfer(
            &src,
            &target,
            false,
            &Progress::default(),
            |_| Ok(temp.clone()),
            |path| {
                win::commit(path, &root.path().join("relocated"))?;
                fs::write(path, b"foreign")
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("ownership"), "{err}");
        assert_eq!(fs::read(temp)?, b"foreign");
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn reports_both_original_and_cleanup_failures() -> io::Result<()> {
        let (root, src, target) = fixture()?;
        let temp = root.path().join(".qc-locked.fcpart");
        let held = OnceLock::new();
        let err = transfer(
            &src,
            &target,
            false,
            &Progress::default(),
            |_| Ok(temp.clone()),
            |path| {
                held.set(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ)
                        .open(path)?,
                )
                .unwrap();
                Err(io::Error::other("simulated failure"))
            },
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("simulated failure; check leftover"),
            "{err}"
        );
        assert!(err.to_string().contains(".qc-locked.fcpart"));
        assert!(!target.exists());
        drop(held);
        assert_eq!(fs::read(temp)?, b"source");
        Ok(())
    }
}
