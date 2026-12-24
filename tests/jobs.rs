#![cfg(windows)]

use quickcopy::{Event, Progress, Status, run};
use std::{fs, io, process::Command, sync::atomic::Ordering::Relaxed};

#[test]
fn drift_between_passes_cannot_report_complete() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("source");
    let dst = dir.path().join("out");
    fs::create_dir(&src)?;
    fs::write(src.join("first"), b"one")?;
    fs::write(src.join("second"), b"two")?;
    let job = Progress::default();
    let result = run(&src, &dst, true, &job, |event| {
        if let Event::ScanComplete = event {
            assert_eq!(job.scanned.load(Relaxed), 2);
            assert_eq!(job.estimated_bytes.load(Relaxed), 6);
            assert!(!dst.exists());
            fs::remove_file(src.join("first")).unwrap();
        }
    });
    assert_eq!(job.status(&result), Status::Partial);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("inventory changed")
    );
    assert_eq!(job.processed.load(Relaxed), 1);
    assert_eq!(job.copied.load(Relaxed), 1);
    assert_eq!(fs::read(dst.join("second"))?, b"two");
    Ok(())
}

#[test]
fn empty_directory_and_zero_byte_jobs_are_complete() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("source");
    let dst = dir.path().join("out");
    fs::create_dir(&src)?;
    for expected in [0, 1] {
        if expected == 1 {
            fs::write(src.join("empty"), [])?;
        }
        let job = Progress::default();
        let result = run(&src, &dst, true, &job, |_| {});
        assert_eq!(job.status(&result), Status::Completed);
        assert_eq!(job.scanned.load(Relaxed), expected);
        assert_eq!(job.copied.load(Relaxed), expected);
        assert_eq!(job.committed.load(Relaxed), 0);
        assert_eq!(job.estimated_bytes.load(Relaxed), 0);
        assert!(dst.is_dir());
    }
    Ok(())
}

#[test]
fn failure_counters_distinguish_file_error_from_cancellation() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("file");
    let dst = dir.path().join("out");
    fs::write(&src, b"source")?;
    fs::create_dir_all(dst.join("file"))?;
    let job = Progress::default();
    let result = run(&src, &dst, true, &job, |_| {});
    assert_eq!(job.status(&result), Status::Failed);
    assert_eq!(job.failed.load(Relaxed), 1);
    assert_eq!(job.committed.load(Relaxed), 0);
    let job = Progress::default();
    let result = run(&src, &dst, false, &job, |_| job.cancel());
    assert_eq!(job.status(&result), Status::Cancelled);
    assert_eq!(job.failed.load(Relaxed), 0);
    assert!(dst.join("file").is_dir());
    Ok(())
}

#[test]
fn sparse_file_contents_are_verified() -> io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("sparse.bin");
    let dst = dir.path().join("dst");
    fs::write(&src, b"head")?;
    let set = Command::new("fsutil.exe")
        .args(["sparse", "setflag"])
        .arg(&src)
        .output()?;
    assert!(set.status.success(), "{set:?}");
    {
        let mut file = fs::OpenOptions::new().write(true).open(&src)?;
        file.seek(SeekFrom::Start(1024 * 1024))?;
        file.write_all(b"tail")?;
    }
    run(&src, &dst, true, &Progress::default(), |_| {})?;
    assert_eq!(fs::read(&src)?, fs::read(dst.join("sparse.bin"))?);
    Ok(())
}

#[test]
fn inaccessible_subtree_stops_scan_before_any_writes() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("source");
    let dst = dir.path().join("out");
    let child = src.join("private");
    fs::create_dir_all(&child)?;
    fs::write(child.join("data"), b"unchanged")?;
    // Restrict directory listing on this one disposable test directory only.
    let acl = |args: &[&str]| Command::new("icacls.exe").arg(&child).args(args).output();
    let deny = acl(&["/deny", "*S-1-1-0:(RD)"])?;
    assert!(deny.status.success(), "{deny:?}");
    let acl_blocks_listing = fs::read_dir(&child).is_err();
    // Elevated accounts can bypass the deny ACE (for example with backup
    // privileges), so hold the directory open without sharing in that case.
    let exclusive = if acl_blocks_listing {
        None
    } else {
        let restore = acl(&["/remove:d", "*S-1-1-0"])?;
        assert!(restore.status.success(), "{restore:?}");
        Some(
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(&child)?,
        )
    };
    let result = run(&src, &dst, false, &Progress::default(), |_| {});
    if acl_blocks_listing {
        let restore = acl(&["/remove:d", "*S-1-1-0"])?;
        assert!(restore.status.success(), "{restore:?}");
    }
    drop(exclusive);
    let err = result.unwrap_err();
    assert!(err.to_string().contains("listing"), "{err}");
    assert!(err.to_string().contains("private"), "{err}");
    if acl_blocks_listing {
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
    assert!(!dst.exists());
    assert_eq!(fs::read(child.join("data"))?, b"unchanged");
    Ok(())
}

#[test]
fn scan_estimate_excludes_streams_and_rerun_commits_nothing() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("document");
    let dst = dir.path().join("out");
    fs::write(&src, b"some")?;
    fs::write(dir.path().join("document:extra"), b"bytes")?;
    for n in [1, 0] {
        let job = Progress::default();
        run(&src, &dst, true, &job, |_| {})?;
        assert_eq!(job.estimated_bytes.load(Relaxed), 4);
        assert_eq!(job.scanned.load(Relaxed), 1);
        assert_eq!(job.processed.load(Relaxed), 1);
        assert_eq!(job.committed.load(Relaxed), n * 9);
        assert_eq!(job.skipped.load(Relaxed), 1 - n);
    }
    Ok(())
}

#[test]
fn cli_report_is_optional_bounded_and_outside_both_trees() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let profile = root.path().join("profile");
    let reports = profile.join("QuickCopy/Reports");
    fs::create_dir(root.path().join("src"))?;
    fs::write(root.path().join("src/data"), b"123")?;
    let command = |local: &std::path::Path, flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_quickcopy"))
            .current_dir(root.path())
            .env("LOCALAPPDATA", local)
            .args(["src", "dst"])
            .args(flags)
            .output()
    };
    let out = command(&profile, &["--report", "--profile"])?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("CopyFileExW:"));
    let file = fs::read_dir(&reports)?.next().unwrap()?.path();
    let text = fs::read_to_string(&file)?;
    assert!(text.contains("Copied 3 bytes"));
    assert!(text.contains("Completed: 1 files copied"));
    assert!(command(&profile, &[])?.status.success());
    assert_eq!(fs::read_dir(&reports)?.count(), 1);
    for tree in ["src", "dst"] {
        let local = root.path().join(tree);
        let out = command(&local, &["--report"])?;
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("report folder overlaps"));
        assert!(!local.join("QuickCopy").exists());
    }
    for n in 1..10 {
        fs::write(reports.join(format!("existing-{n}")), b"keep")?;
    }
    let out = command(&profile, &["--report"])?;
    assert!(String::from_utf8_lossy(&out.stderr).contains("report limit reached"));
    assert_eq!(fs::read_dir(&reports)?.count(), 10);
    assert_eq!(fs::read_to_string(file)?, text);
    Ok(())
}
