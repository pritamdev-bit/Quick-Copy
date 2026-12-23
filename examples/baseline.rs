//! Disposable, same-volume benchmark. Run from the project root after cargo build --release.
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime},
};

const SEED: u64 = 20261223;
const MIB: u64 = 1024 * 1024;

fn generate(root: &Path, dataset: &str) -> io::Result<()> {
    let mut state = SEED;
    let (small, large, size) = match dataset {
        "small" => (5000, 0, 0),
        "large" => (0, 2, 128 * MIB),
        "mixed" => (500, 2, 16 * MIB),
        _ => unreachable!(),
    };
    let mut buffer = vec![0; MIB as usize];
    for i in 0..(small + large) {
        let dir = root.join(format!("group-{:02}", i % 20));
        fs::create_dir_all(&dir)?;
        let mut file = fs::File::create_new(dir.join(format!("{i}.bin")))?;
        let mut remaining = if i < small { (1 + i % 50) * 1024 } else { size };
        while remaining > 0 {
            let n = remaining.min(MIB) as usize;
            for word in buffer[..n].as_chunks_mut::<8>().0 {
                // Reproducible test data, independent of filesystem ordering.
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                word.copy_from_slice(&state.to_le_bytes());
            }
            file.write_all(&buffer[..n])?;
            remaining -= n as u64;
        }
    }
    if dataset == "mixed" {
        fs::create_dir_all(root.join("nested/empty"))?;
        fs::File::create_new(root.join("nested/zero"))?;
    }
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
struct FileInfo {
    size: u64,
    digest: [u8; 32],
    modified: SystemTime,
    attributes: u32,
}

fn manifest(root: &Path) -> io::Result<BTreeMap<PathBuf, Option<FileInfo>>> {
    let mut entries = BTreeMap::new();
    let mut dirs = vec![root.to_owned()];
    let mut buf = vec![0; 128 * 1024];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let rel = path.strip_prefix(root).unwrap().to_owned();
            let meta = item.metadata()?;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(io::Error::other("unexpected reparse point"));
            }
            if meta.is_dir() {
                dirs.push(path);
                entries.insert(rel, None);
                continue;
            }
            let mut hash = Sha256::new();
            let mut file = fs::File::open(path)?;
            loop {
                let count = file.read(&mut buf)?;
                if count == 0 {
                    break;
                }
                hash.update(&buf[..count]);
            }
            entries.insert(
                rel,
                Some(FileInfo {
                    size: meta.len(),
                    digest: hash.finalize().into(),
                    modified: meta.modified()?,
                    attributes: meta.file_attributes(),
                }),
            );
        }
    }
    Ok(entries)
}

fn check_space(base: &Path) -> io::Result<()> {
    let disk = fs::metadata(base)?;
    if !disk.is_dir() || quickcopy::available_bytes(base)? < 3 * 1024 * MIB {
        return Err(io::Error::other(
            "benchmark needs 3 GiB free including reserve",
        ));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let base = env::current_dir()?;
    if !base
        .to_string_lossy()
        .to_ascii_uppercase()
        .starts_with("D:\\")
    {
        return Err(io::Error::other("run from the project on D:"));
    }
    let cli = env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("quickcopy.exe");
    if !cli.is_file() {
        return Err(io::Error::other("build the release CLI first"));
    }
    let robocopy = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32/robocopy.exe");
    let mut reports = base.join("target/baseline");
    let mut workers = None;
    let args: Vec<_> = env::args().skip(1).collect();
    let (resume, datasets) = match args.as_slice() {
        [] => (false, vec!["small", "large", "mixed"]),
        [flag, number, data]
            if flag == "--workers" && matches!(data.as_str(), "small" | "large" | "mixed") =>
        {
            let n: usize = number.parse().map_err(io::Error::other)?;
            if !(1..=16).contains(&n) {
                return Err(io::Error::other("worker count must be 1 to 16"));
            }
            workers = Some(n);
            reports.push(format!("workers-{n}/{data}"));
            (false, vec![data.as_str()])
        }
        [flag, data]
            if flag == "--resume" && matches!(data.as_str(), "small" | "large" | "mixed") =>
        {
            (true, vec![data.as_str()])
        }
        _ => {
            return Err(io::Error::other(
                "usage: baseline [--resume DATASET | --workers N DATASET]",
            ));
        }
    };
    fs::create_dir_all(&reports)?;
    let path = reports.join("timings.csv");
    let previous = if resume {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let mut csv = fs::OpenOptions::new()
        .write(true)
        .create(!resume)
        .append(resume)
        .truncate(!resume)
        .open(path)?;
    if !resume {
        writeln!(csv, "dataset,route,tool,round,seconds,validation")?;
    }
    for dataset in datasets {
        check_space(&base)?;
        let scratch = tempfile::Builder::new()
            .prefix(".quickcopy-bench-")
            .tempdir_in(&base)?;
        let source = scratch.path().join("source");
        generate(&source, dataset)?;
        let expected = manifest(&source)?;
        let suffix = if previous
            .lines()
            .any(|row| row.starts_with(&format!("{dataset},")))
        {
            "-resumed"
        } else {
            ""
        };
        let mut log = io::BufWriter::new(fs::File::create(
            reports.join(format!("{dataset}{suffix}.txt")),
        )?);
        writeln!(log, "seed={SEED}")?;
        for (name, info) in &expected {
            writeln!(log, "{name:?}\t{info:?}")?;
        }
        log.flush()?;
        let mut tools = ["quickcopy", "robocopy", "robocopy-mt16"];
        for round in 1..=5 {
            for tool in tools {
                if workers.is_some() && tool != "quickcopy" {
                    continue;
                }
                let prefix = format!("{dataset},D-to-D,{tool},{round},");
                if previous
                    .lines()
                    .any(|row| row.starts_with(&prefix) && row.ends_with(",ok"))
                {
                    continue;
                }
                check_space(&base)?;
                let out = tempfile::tempdir_in(scratch.path())?;
                let mut cmd = Command::new(if tool == "quickcopy" { &cli } else { &robocopy });
                cmd.arg(&source).arg(out.path());
                if let Some(count) = workers {
                    cmd.arg("--workers").arg(count.to_string());
                } else if tool != "quickcopy" {
                    cmd.args([
                        "/E",
                        "/COPY:DAT",
                        "/XJ",
                        "/R:0",
                        "/W:0",
                        "/NP",
                        "/NFL",
                        "/NDL",
                    ]);
                    if tool == "robocopy-mt16" {
                        cmd.arg("/MT:16");
                    }
                }
                let start = Instant::now();
                let result = cmd.output()?;
                let seconds = start.elapsed().as_secs_f64();
                let success = if tool == "quickcopy" {
                    result.status.success()
                } else {
                    matches!(result.status.code(), Some(0..=7))
                };
                if !success || manifest(out.path())? != expected {
                    return Err(io::Error::other(format!(
                        "{dataset} {tool} failed validation: {result:?}"
                    )));
                }
                let line = format!("{dataset},D-to-D,{tool},{round},{seconds:.4},ok");
                writeln!(csv, "{line}")?;
                println!("{line}");
                out.close()?;
            }
            tools.rotate_left(1);
        }
        scratch.close()?;
    }
    Ok(())
}
