#![cfg(windows)]

use quickcopy::{Event, Progress, Status, run_paste};
use std::{fs, io, path::PathBuf, process::Command, sync::atomic::Ordering::Relaxed};

fn paths(items: &[&std::path::Path]) -> Vec<PathBuf> {
    items.iter().map(|path| path.to_path_buf()).collect()
}

#[test]
fn paste_keeps_top_level_names_and_merges_folders_without_replacing() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fs::create_dir_all(src.join("folder/sub"))?;
    fs::create_dir_all(src.join("folder/empty"))?;
    fs::create_dir_all(dst.join("folder"))?;
    fs::write(src.join("note.txt"), b"new note")?;
    fs::write(src.join("folder/inside.txt"), b"nested")?;
    fs::write(src.join("folder/sub/deep.txt"), b"deep")?;
    fs::write(dst.join("folder/existing.txt"), b"keep me")?;
    fs::write(dst.join("note.txt"), b"old note")?;

    let job = Progress::default();
    let result = run_paste(
        &paths(&[&src.join("note.txt"), &src.join("folder")]),
        &dst,
        true,
        &job,
        |_| {},
    );
    assert_eq!(job.status(&result), Status::Completed, "{result:?}");
    assert_eq!(fs::read(dst.join("note.txt"))?, b"old note");
    assert_eq!(fs::read(dst.join("folder/existing.txt"))?, b"keep me");
    assert_eq!(fs::read(dst.join("folder/inside.txt"))?, b"nested");
    assert_eq!(fs::read(dst.join("folder/sub/deep.txt"))?, b"deep");
    assert!(dst.join("folder/empty").is_dir());
    assert!(!dst.join("note.txt.txt").exists());
    assert!(!dst.join("inside.txt").exists());
    assert_eq!(
        (job.scanned.load(Relaxed), job.processed.load(Relaxed)),
        (3, 3)
    );
    assert_eq!(
        (job.copied.load(Relaxed), job.skipped.load(Relaxed)),
        (2, 1)
    );
    assert_eq!(job.failed.load(Relaxed), 0);

    let job = Progress::default();
    run_paste(
        &paths(&[&src.join("note.txt"), &src.join("folder")]),
        &dst,
        false,
        &job,
        |_| {},
    )?;
    assert_eq!(
        (job.copied.load(Relaxed), job.skipped.load(Relaxed)),
        (0, 3)
    );
    assert_eq!(fs::read(dst.join("note.txt"))?, b"old note");
    Ok(())
}

#[test]
fn paste_preflight_rejects_overlap_self_copy_duplicates_and_type_conflicts() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    let other = root.path().join("other");
    fs::create_dir_all(src.join("folder"))?;
    fs::create_dir_all(dst.join("blocking"))?;
    fs::create_dir_all(&other)?;
    fs::write(src.join("folder/a.txt"), b"source")?;
    fs::write(src.join("blocking"), b"file against folder")?;
    fs::write(dst.join("kept.txt"), b"kept")?;
    fs::write(other.join("folder"), b"file")?;

    let cases: Vec<(Vec<PathBuf>, PathBuf)> = vec![
        (paths(&[&src.join("folder")]), dst.join("missing")), // destination must exist
        (paths(&[&src.join("folder")]), src.join("folder")),  // folder into itself
        (paths(&[&src.join("folder")]), src.clone()), // folder to its parent recreates itself
        (paths(&[&src.join("folder")]), src.join("folder/out")), // destination inside source
        (paths(&[&dst.join("kept.txt")]), dst.clone()), // file onto itself
        (
            paths(&[&src.join("folder"), &other.join("folder")]),
            dst.clone(),
        ), // duplicate target names
        (paths(&[&src.join("blocking")]), dst.clone()), // file over existing folder
        (paths(&[&src.join("folder")]), dst.join("kept.txt")), // destination must be a folder
    ];
    for (items, destination) in cases {
        let job = Progress::default();
        let mut scanned = false;
        let result = run_paste(&items, &destination, true, &job, |event| {
            if matches!(event, Event::ScanComplete) {
                scanned = true;
            }
        });
        assert_eq!(
            job.status(&result),
            Status::Failed,
            "{items:?} -> {destination:?}"
        );
        assert!(!scanned, "{items:?} -> {destination:?}");
        assert_eq!(job.transferred(), 0);
        assert_eq!(job.copied.load(Relaxed), 0);
    }
    assert_eq!(fs::read(dst.join("kept.txt"))?, b"kept");
    assert_eq!(fs::read(src.join("folder/a.txt"))?, b"source");
    Ok(())
}

#[test]
fn paste_rejects_unsupported_top_level_items_before_scanning_or_writing() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    let elsewhere = root.path().join("elsewhere");
    let link = src.join("junction");
    fs::create_dir_all(&src)?;
    fs::create_dir_all(&dst)?;
    fs::create_dir_all(&elsewhere)?;
    fs::write(src.join("first.txt"), b"first")?;
    let command = Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&link)
        .arg(&elsewhere)
        .output()?;
    assert!(command.status.success(), "{command:?}");
    let job = Progress::default();
    let result = run_paste(
        &paths(&[&src.join("first.txt"), &link]),
        &dst,
        false,
        &job,
        |_| {},
    );
    assert_eq!(job.status(&result), Status::Failed);
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("Unsupported paste item") || err.contains("Cannot access"),
        "{err}"
    );
    assert_eq!(job.transferred(), 0);
    assert!(fs::read_dir(&dst)?.next().is_none());
    fs::remove_dir(&link)?;
    Ok(())
}

#[test]
fn paste_cancelled_before_start_writes_nothing() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fs::create_dir_all(src.join("folder"))?;
    fs::create_dir_all(&dst)?;
    fs::write(src.join("folder/a"), b"a")?;
    fs::write(src.join("folder/b"), b"b")?;
    let job = Progress::default();
    job.cancel();
    let result = run_paste(&paths(&[&src.join("folder")]), &dst, false, &job, |event| {
        assert!(!matches!(event, Event::ScanComplete));
    });
    assert_eq!(job.status(&result), Status::Cancelled);
    assert_eq!(job.transferred(), 0);
    assert!(fs::read_dir(&dst)?.next().is_none());
    Ok(())
}

#[test]
fn paste_drift_after_scan_fails_but_keeps_committed_files() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    let folder = src.join("folder");
    fs::create_dir_all(&folder)?;
    fs::create_dir_all(&dst)?;
    fs::write(folder.join("one.txt"), b"one")?;
    fs::write(folder.join("two.txt"), b"two")?;
    let job = Progress::default();
    let result = run_paste(&paths(&[&folder]), &dst, false, &job, |event| {
        if matches!(event, Event::ScanComplete) {
            fs::remove_file(folder.join("two.txt")).unwrap();
        }
    });
    assert_eq!(job.status(&result), Status::Partial);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("inventory changed")
    );
    assert_eq!(job.copied.load(Relaxed), 1);
    assert_eq!(fs::read(dst.join("folder/one.txt"))?, b"one");
    assert!(!dst.join("folder/two.txt").exists());
    Ok(())
}

#[test]
fn paste_recheck_rejects_source_replaced_after_scan_before_any_write() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fs::create_dir_all(&src)?;
    fs::create_dir_all(&dst)?;
    let one = src.join("one.txt");
    fs::write(&one, b"one")?;
    let job = Progress::default();
    let result = run_paste(&paths(&[&one]), &dst, false, &job, |event| {
        if matches!(event, Event::ScanComplete) {
            fs::rename(&one, src.join("moved.txt")).unwrap();
            fs::write(&one, b"replacement").unwrap();
        }
    });
    assert_eq!(job.status(&result), Status::Failed);
    assert_eq!(job.transferred(), 0);
    assert!(fs::read_dir(&dst)?.next().is_none());
    Ok(())
}
