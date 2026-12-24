#![cfg(windows)]

use quickcopy::{Progress, copy};
use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::Ordering::Relaxed,
};

fn job(src: &Path, dst: &Path) -> io::Result<Progress> {
    let progress = Progress::default();
    copy(src, dst, true, &progress, |_, _| {})?;
    Ok(progress)
}

#[test]
fn overlapping_roots_are_rejected_before_writes() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("Source");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("sample"), b"unchanged").unwrap();
    for dst in [
        src.clone(),
        root.path().to_owned(),
        src.join("new/child"),
        root.path().join("SOURCE/nested"),
    ] {
        let err = job(&src, &dst).err().expect("overlap accepted");
        assert!(err.to_string().contains("overlap"), "{err}");
    }
    assert_eq!(fs::read_dir(&src).unwrap().count(), 1);
    assert_eq!(fs::read(src.join("sample")).unwrap(), b"unchanged");
}

#[test]
fn pre_cancel_creates_nothing() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("empty");
    fs::create_dir(&src).unwrap();
    let dst = root.path().join("out");
    let p = Progress::default();
    p.cancel();
    assert_eq!(
        copy(&src, &dst, false, &p, |_, _| {}).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert!(!dst.exists());
}

#[test]
fn streams_and_timestamps_survive_and_rerun_only_skips() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("example.txt");
    let dst = root.path().join("new/output");
    let ads = "example.txt:ReviewMetadata";
    fs::write(&src, b"hello")?;
    fs::write(root.path().join(ads), b"data")?;
    let p = job(&src, &dst)?;
    assert_eq!(p.committed.load(Relaxed), 9);
    assert_eq!(fs::read(dst.join(ads))?, b"data");
    assert_eq!(fs::read(dst.join("example.txt"))?, b"hello");
    assert_eq!(
        fs::metadata(&src)?.modified()?,
        fs::metadata(dst.join("example.txt"))?.modified()?
    );
    let p = Progress::default();
    let mut reasons = vec![];
    copy(&src, &dst, true, &p, |path, reason| {
        reasons.push((path.to_owned(), reason.to_owned()))
    })?;
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons[0].1, "already exists");
    assert_eq!(fs::canonicalize(&reasons[0].0)?, fs::canonicalize(&src)?);
    assert_eq!(p.committed.load(Relaxed), 0);
    assert_eq!(p.transferred(), 0);
    assert_eq!(p.skipped.load(Relaxed), 1);
    assert_eq!(fs::read(src)?, b"hello");
    assert_eq!(fs::read(root.path().join(ads))?, b"data");
    Ok(())
}

#[test]
fn tree_preserves_empty_files_and_directories_and_skips_locked_input() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fs::create_dir_all(src.join("日本語/empty"))?;
    fs::write(src.join("日本語/file"), b"")?;
    fs::write(src.join("locked"), b"data")?;
    let _locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(src.join("locked"))?;
    let p = job(&src, &dst)?;
    assert_eq!(p.copied.load(Relaxed), 1);
    assert_eq!(p.skipped.load(Relaxed), 1);
    assert!(dst.join("日本語/empty").is_dir());
    assert!(dst.join("日本語/file").is_file());
    assert!(!dst.join("locked").exists());
    Ok(())
}

#[test]
fn rejects_nonlocal_or_ambiguous_paths() {
    let root = tempfile::tempdir().unwrap();
    for bad in [
        r"C:folder",
        r"\\host\share",
        r"\\.\C:",
        r"C:\NUL",
        r"file:ads",
        r"dir.",
        r"..\src",
    ] {
        assert!(
            job(&PathBuf::from(bad), &root.path().join("out")).is_err(),
            "{bad}"
        );
    }
    assert!(!root.path().join("out").exists());
}

#[test]
fn read_only_source_and_output_keep_their_attributes() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("sample.txt");
    let dst = root.path().join("output");
    fs::write(&source, b"unchanged")?;
    let mut flags = fs::metadata(&source)?.permissions();
    flags.set_readonly(true);
    fs::set_permissions(&source, flags)?;
    job(&source, &dst)?;
    for path in [source, dst.join("sample.txt")] {
        assert!(fs::metadata(&path)?.permissions().readonly());
        assert_eq!(fs::read(path)?, b"unchanged");
    }
    root.close()
}

#[test]
fn rejects_same_file_hardlink() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("data");
    let dst = root.path().join("out");
    fs::create_dir(&dst)?;
    fs::write(&src, b"do not change")?;
    fs::hard_link(&src, dst.join("data"))?;
    assert!(job(&src, &dst).is_err());
    assert_eq!(fs::read(&src)?, b"do not change");
    Ok(())
}

#[test]
fn directory_junctions_cannot_redirect_writes() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("input");
    let dst = root.path().join("output");
    let elsewhere = root.path().join("elsewhere");
    fs::create_dir_all(src.join("child"))?;
    fs::create_dir(&dst)?;
    fs::create_dir(&elsewhere)?;
    fs::write(src.join("child/data"), b"original")?;
    fs::write(elsewhere.join("marker"), b"unchanged")?;
    for link in [src.join("redirect"), dst.join("child")] {
        let command = Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(&elsewhere)
            .output()?;
        assert!(
            command.status.success(),
            "{}",
            String::from_utf8_lossy(&command.stderr)
        );
    }
    assert!(job(&src, &dst).is_err());
    assert!(job(&src, &dst.join("child/nested")).is_err());
    assert!(job(&src.join("redirect"), &dst).is_err());
    let valid = root.path().join("valid");
    assert_eq!(job(&src, &valid)?.skipped.load(Relaxed), 1);
    assert!(!valid.join("redirect").exists());
    assert_eq!(fs::read(elsewhere.join("marker"))?, b"unchanged");
    assert_eq!(fs::read_dir(&elsewhere)?.count(), 1);
    Ok(())
}

#[test]
fn long_paths_and_near_limit_names_do_not_extend_the_temp_name() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    let deep = PathBuf::from("a".repeat(120)).join("b".repeat(120));
    let file = deep.join("c".repeat(250));
    fs::create_dir_all(src.join(&deep))?;
    fs::write(src.join(&file), b"long")?;
    job(&src, &dst)?;
    assert_eq!(fs::read(dst.join(file))?, b"long");
    Ok(())
}

#[test]
fn cli_identifies_missing_source_before_creating_destination() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    for input in ["missing", r"missing parent\folder"] {
        let source = root.path().join(input);
        let output = Command::new(env!("CARGO_BIN_EXE_quickcopy"))
            .current_dir(root.path())
            .arg(&source)
            .args(["output", "--workers", "4", "--verify"])
            .output()?;
        let message = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1));
        assert!(message.contains("Source not found"), "{message}");
        assert!(message.contains(&*source.to_string_lossy()), "{message}");
        assert!(output.stdout.is_empty());
        assert!(!root.path().join("output").exists());
    }
    Ok(())
}

#[test]
fn cli_verifies_and_never_replaces_existing_file() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(root.path().join("data"), b"original")?;
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_quickcopy"))
            .current_dir(root.path())
            .args(["data", "out", "--verify"])
            .output()
    };
    let first = run()?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    fs::write(root.path().join("out/data"), b"other")?;
    let second = run()?;
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stdout).contains("0 bytes committed, 1 skipped"));
    assert_eq!(fs::read(root.path().join("out/data"))?, b"other");
    Ok(())
}
