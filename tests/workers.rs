#![cfg(windows)]

use quickcopy::{Event, Progress, Status, run};
use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::Ordering::Relaxed,
};

fn fixture(dir: &Path, byte: u8, count: usize) -> io::Result<()> {
    fs::create_dir(dir)?;
    for n in 0..count {
        fs::write(dir.join(format!("{n:03}.dat")), vec![byte; n * 512 + 1])?;
    }
    Ok(())
}

#[test]
fn worker_bounds_apply_before_writes() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    for arg in ["0", "17", "-1", "nan"] {
        let result = Command::new(env!("CARGO_BIN_EXE_quickcopy"))
            .args(["src", "out", "--workers", arg])
            .current_dir(root.path())
            .output()?;
        assert_eq!(result.status.code(), Some(2));
    }
    assert!(!root.path().join("out").exists());
    Ok(())
}

#[test]
fn bounded_workers_commit_and_skip_consistently() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    fixture(&src, 9, 41)?;
    fs::write(src.join("001.dat:extra"), b"metadata")?;
    for count in [1, 2, 4, 8, 16] {
        let dst = root.path().join(format!("out-{count}"));
        for pass in 0..2 {
            let job = Progress::default().with_workers(count)?;
            run(&src, &dst, true, &job, |_| {})?;
            assert_eq!(job.scanned.load(Relaxed), 41);
            assert_eq!(job.processed.load(Relaxed), 41);
            assert_eq!(job.copied.load(Relaxed), 41 * (1 - pass));
            assert_eq!(job.skipped.load(Relaxed), 41 * pass);
            assert_eq!(
                job.committed.load(Relaxed),
                (820 * 512 + 41 + 8) * (1 - pass)
            );
        }
        assert_eq!(fs::read(dst.join("001.dat:extra"))?, b"metadata");
        assert_eq!(fs::read_dir(dst)?.count(), 41);
    }
    Ok(())
}

#[test]
fn cancelling_a_full_queue_drains_commits_and_cleans_staging() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fixture(&src, 5, 48)?;
    let job = Progress::default().with_workers(4)?;
    let result = run(&src, &dst, true, &job, |event| {
        if let Event::Copied(_, _) = event {
            job.cancel();
        }
    });
    assert_eq!(job.status(&result), Status::Cancelled);
    let copied = job.copied.load(Relaxed);
    assert!((1..=8).contains(&copied));
    assert_eq!(job.failed.load(Relaxed), 0);
    assert_eq!(fs::read_dir(&dst)?.count() as u64, copied);
    for item in fs::read_dir(dst)? {
        let entry = item?;
        assert_eq!(
            fs::read(entry.path())?,
            fs::read(src.join(entry.file_name()))?
        );
    }
    Ok(())
}

#[test]
fn worker_error_preserves_cause_and_joins_siblings() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fixture(&src, 1, 40)?;
    fs::create_dir_all(dst.join("004.dat"))?;
    let job = Progress::default().with_workers(4)?;
    let result = run(&src, &dst, true, &job, |_| {});
    assert!(matches!(
        job.status(&result),
        Status::Failed | Status::Partial
    ));
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("incompatible destination")
    );
    assert_eq!(job.failed.load(Relaxed), 1);
    assert_eq!(
        fs::read_dir(&dst)?.count() as u64,
        job.copied.load(Relaxed) + 1
    );
    assert!(dst.join("004.dat").is_dir());
    Ok(())
}

#[test]
fn competing_processes_never_replace_a_winner() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let dst = root.path().join("output");
    fs::create_dir(&dst)?;
    fs::write(dst.join("000.dat"), b"existing")?;
    for byte in [1, 2] {
        fixture(&root.path().join(byte.to_string()), byte, 48)?;
    }
    let launch = |name: &str| {
        Command::new(env!("CARGO_BIN_EXE_quickcopy"))
            .current_dir(root.path())
            .args([name, "output", "--workers", "4", "--verify"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    let a = launch("1")?;
    let b = launch("2")?;
    let mut committed = 0;
    for result in [a.wait_with_output()?, b.wait_with_output()?] {
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let summary = String::from_utf8_lossy(&result.stdout);
        committed += summary
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<usize>()
            .unwrap();
    }
    assert_eq!(committed, 47);
    assert_eq!(fs::read_dir(&dst)?.count(), 48);
    assert_eq!(fs::read(dst.join("000.dat"))?, b"existing");
    for i in 1..48 {
        let contents = fs::read(dst.join(format!("{i:03}.dat")))?;
        assert!(matches!(contents[0], 1 | 2));
        assert_eq!(contents, vec![contents[0]; i * 512 + 1]);
    }
    Ok(())
}
