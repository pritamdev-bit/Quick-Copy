# Archived v4 — unsafe starter: can overwrite existing files. Use the [current plan](../plan.md).

A multi-threaded file copy tool for Windows that is much faster than Explorer's copy and competitive with `robocopy /MT`, with a progress UI (progress bar, percent, speed graph, cancel button) and a strong focus on not breaking the PC.

**Order of work:** get a correct, safe engine first, measure it, and only then add the UI.

**What changed in v4:** the app is Windows only, so Windows' own `CopyFileExW` replaces the manual copy loop in Phase 2, and the Linux and Mac builds are dropped.

---

## Core concept

A copy has two kinds of work: moving bytes, and per-file overhead (open, create, metadata, antivirus check, close). A parallel tool can't raise the SSD's raw speed, but it can overlap the per-file overhead so the drive never sits idle.

- **Many small files:** can be dramatically faster than Explorer.
- **A few huge files:** about the same as Windows, since the SSD is already the limit.
- **Same SSD, C: to D::** reads and writes compete, so there is a hard ceiling.
- **Windows Defender** scans every file regardless of the tool, and is often the real bottleneck for small files.

**Will the UI slow the copy?** Not if built correctly. Copy threads never touch the UI. They only add to shared atomic counters and check shared atomic flags. The UI runs on its own thread and reads those counters about 10 times per second.

**Realistic goal:** much faster than Explorer, about equal to `robocopy /MT`. The real advantages over robocopy are the UI, the safety rules, and possibly large-file chunking on NVMe drives. Set the exact numeric target only after the Phase 0 results.

---

## Safety rules (apply to every phase)

- Never delete or modify the source.
- Write to a uniquely named temp file (`name.<process id>.fcpart`) that must not already exist, then rename it only when fully copied.
- Cancel, errors, and disk full must remove the temp file. A crash or power cut can still leave one behind.
- Never overwrite an existing destination file by default, and report every skipped file.
- Cap threads (8 is a good default) and use 1 MB chunks, so memory use stays small and predictable.
- Check the cancel flag before touching the disk and between chunks, so cancel responds within a fraction of a second.
- Test on spare folders first, never on your only copy of important data.

---

## Phase 0: Baseline and test data (about 1 day)

Get numbers to beat before writing the tool.

- [ ] Make three test folders:
  - Many small files (e.g. 50,000 files of 1-50 KB)
  - A few large files (e.g. 3 files of 2-5 GB)
  - A mixed folder
- [ ] Time each one with Explorer, `robocopy /E`, and `robocopy /E /MT:16`.
- [ ] Test C: to D: on the same SSD, since that is the real use case.
- [ ] Record the results in a small table.
- [ ] Note Task Manager disk activity and CPU (Defender) during each run.

**Done when:** you have a baseline table and a written target based on it (for example, "within 10% of `robocopy /MT:16` on mixed data, 3x faster than Explorer on small files").

---

## Phase 1: Command-line engine (2-3 days)

The simplest working version, no UI, in Rust.

- [ ] Walk the source and create all folders first.
- [ ] Copy files in parallel with a capped thread pool (`rayon` + `walkdir`).
- [ ] Write to a unique temp file, then rename when complete.
- [ ] One cleanup path: any failure or cancel removes the temp file.
- [ ] Check the cancel flag before creating any file, and between chunks.
- [ ] Never overwrite existing files, never touch the source.
- [ ] Shared atomics: `total_bytes`, `copied_bytes`, `cancel`, and `paused` (checked between chunks, so pause in Phase 5 isn't a rewrite).
- [ ] Keep a list of skipped files for the final summary.
- [ ] Print percent and MB/s to the terminal every 100 ms.

**Done when:** it copies all three test folders correctly, Ctrl+C leaves no temp files, and a deliberately failed copy (for example, a full destination) also leaves none.

---

## Phase 2: Safety and correctness (3-5 days)

This is what keeps it from breaking the PC.

- [ ] **Errors:** locked files, access denied, and disk full should skip or stop cleanly, never crash. Collect failures into a list shown at the end.
- [ ] **Free space check** before starting.
- [ ] **Leftover temp files** from a crash: find and report them.
- [ ] **Late overwrite:** rename the temp file with `MoveFileExW` without the replace-existing flag, so it fails if a file appeared at the destination. Rust's `fs::rename` would replace it.
- [ ] **Switch `copy_file` to `CopyFileExW`** (from the `windows-sys` or `windows` crate). Copy to the temp file with `COPY_FILE_FAIL_IF_EXISTS`, update the counters in its progress callback, and return `PROGRESS_CANCEL` to cancel. It keeps file attributes and alternate data streams.
- [ ] **Permissions (ACLs):** `CopyFileExW` does not copy them; new files inherit from the destination folder. Decide whether that is acceptable.
- [ ] **Links:** safest default is to skip symlinks and junctions and warn.
- [ ] **Long paths** (over 260 characters) on Windows.
- [ ] **Same-folder trap:** refuse to copy a folder into itself.
- [ ] **Optional verify mode:** hash source and destination after copying. Off by default because it costs time.
- [ ] **Log file** of what was copied, skipped, and failed.

**Done when:** you can test every one of these cases deliberately and the tool behaves sensibly.

---

## Phase 3: Speed tuning (3-6 days)

Change one thing at a time and re-run the Phase 0 benchmark after each change.

1. [ ] Thread count (try 4, 8, 16, 32).
2. [ ] Buffer size (256 KB, 1 MB, 4 MB).
3. [ ] **Large-file flag:** try `COPY_FILE_NO_BUFFERING` for very large files and benchmark it.
4. [ ] Small-file strategy: handle many small files together so the drive never goes idle.
5. [ ] Large files: split into chunks so several threads write one file (mainly helps NVMe and network shares).
6. [ ] Unbuffered I/O and block cloning on filesystems that support it (verify each call exists first).
7. [ ] Auto-detect drive type (SSD vs HDD vs network) and pick sensible thread defaults, since HDDs get slower with too many threads.

**Done when:** you hit the Phase 0 target, or you know why you can't (usually the SSD or Defender is the limit).

---

## Phase 4: Progress UI (3-5 days)

Tauri v2 with a plain HTML front end. The engine stays unchanged.

- [ ] Tauri commands: `start_copy`, `cancel_copy` (and later `pause_copy`).
- [ ] **Scanning state:** the total size isn't known until the folder scan finishes, which can take a while on huge trees. Show "Scanning... N files found" first, then switch to the progress bar.
- [ ] A ticker reads the counters every ~100 ms and sends `{copied, total}` to the front end (check exact event API names in your IDE, since Tauri v2 differs from v1).
- [ ] UI shows:
  - Progress bar
  - Percent
  - Speed (MB/s)
  - Time remaining (use a smoothed average so it doesn't jump around)
  - File count
  - **Cancel** button
- [ ] **Speed graph:** a canvas line chart with one point per tick.
- [ ] Copy threads never touch the UI; they only update the atomics.

**Done when:** the UI shows live progress and copy speed with the UI is within a couple of percent of the CLI speed.

---

## Phase 5: Usability (3-4 days)

- [ ] Folder pickers and drag and drop.
- [ ] Conflict choices: skip, overwrite, keep both (rename).
- [ ] Pause and resume (uses the `paused` flag from Phase 1).
- [ ] Queue for several copy jobs.
- [ ] Final summary screen: copied, skipped (with the list), failed, time taken.

---

## Phase 6: Testing and hardening (4-6 days)

Try to break it on purpose.

- [ ] Cancel at 1%, 50%, and 99%, and confirm no temp files remain.
- [ ] Pull a USB drive mid-copy.
- [ ] Fill the destination disk.
- [ ] Copy with Defender active.
- [ ] Copy 500,000 tiny files and watch memory use (the entry list is held in memory, so consider streaming the walk if RAM grows too much).
- [ ] Run it twice on the same folders (skip behavior and summary).

**Done when:** none of these cases leaves corrupt files, leftover temp files, or a crashed app.

---

## Phase 7: Packaging and extras (optional, 4-8 days)

- [ ] Windows installer through Tauri's bundler.
- [ ] Right-click "Copy with FastCopy" shell integration. This is the riskiest and fiddliest part: Windows 11's new context menu needs a different mechanism than the classic one. Keep it last, optional, and easy to uninstall.

---

## Rough timeline

- **Best case:** 3-5 weeks of part-time work.
- **Safer estimate:** 6-8 weeks, since Windows edge cases (locked files, long paths, drive removal) usually take longer than expected.

The first real milestone is the end of Phase 1: a command-line tool that already works.

---

## Biggest risks

| Risk | Why it matters |
| --- | --- |
| Windows Defender | May cap gains on small files no matter what the tool does |
| Same-SSD copies | Reads and writes compete, so there is a hard speed ceiling |
| Beating robocopy | It is mature and already parallel, so aim to match it and win on UI and safety |
| Lost metadata | A manual copy loop skips ACLs and alternate data streams unless handled |
| Windows API details | Verify each call exists in the crate docs or IDE before building on it |
| Shell integration | Can affect the whole system, so do it last and keep it removable |

---

## Phase 1 engine starter (Rust)

`Cargo.toml` needs `rayon`, `walkdir`, and `ctrlc`. This code was compiled and tested on Linux, **not on Windows**. It is the Phase 1 version; Phase 2 replaces its copy loop with `CopyFileExW`.

```rust
use rayon::prelude::*;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};
use walkdir::WalkDir;

#[derive(Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub copied_bytes: AtomicU64,
    pub cancel: AtomicBool,
    pub paused: AtomicBool,
    pub skipped: Mutex<Vec<PathBuf>>, // existing files we did not overwrite
    pub failed: Mutex<Vec<String>>,   // everything that could not be copied
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

fn copy_file(src: &Path, dst: &Path, p: &Progress) -> io::Result<()> {
    // check cancel BEFORE touching the disk
    if p.cancel.load(Ordering::Relaxed) {
        return Err(cancelled());
    }

    if dst.exists() {
        // never overwrite; count it as done so the percent stays correct, and remember it
        p.copied_bytes.fetch_add(fs::metadata(src)?.len(), Ordering::Relaxed);
        p.skipped.lock().unwrap().push(dst.to_path_buf());
        return Ok(());
    }

    // unique temp name, so we never collide with a real file called "something.part"
    let mut tmp = dst.as_os_str().to_owned();
    tmp.push(format!(".{}.fcpart", std::process::id()));
    let tmp = PathBuf::from(tmp);

    let mut input = File::open(src)?;
    let modified = input.metadata()?.modified()?;
    // create_new fails instead of wiping a file that already exists
    let mut output = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let mut buf = vec![0u8; 1024 * 1024]; // 1 MB

    // run the copy loop and keep its result, so cleanup happens in ONE place
    let result = (|| -> io::Result<()> {
        loop {
            // pause: wait here, but still react to cancel
            while p.paused.load(Ordering::Relaxed) && !p.cancel.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
            if p.cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                output.set_modified(modified)?; // keep the original "date modified"
                return Ok(());
            }
            output.write_all(&buf[..n])?;
            p.copied_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
    })();

    drop(output); // must be closed before rename or delete on Windows
    match result {
        Ok(()) => fs::rename(&tmp, dst),
        Err(e) => {
            let _ = fs::remove_file(&tmp); // cancel AND errors both clean up
            Err(e)
        }
    }
}

pub fn run_copy(src: &Path, dst: &Path, threads: usize, p: &Progress) -> io::Result<()> {
    if !src.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "source folder not found"));
    }
    let fail = |msg: String| p.failed.lock().unwrap().push(msg);

    // unreadable folders are recorded, not silently dropped
    let mut entries = Vec::new();
    for item in WalkDir::new(src) {
        match item {
            Ok(e) => entries.push(e),
            Err(err) => fail(err.to_string()),
        }
    }

    // 1. total size, so the UI can show a percent
    let total: u64 = entries
        .iter()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum();
    p.total_bytes.store(total, Ordering::Relaxed);

    // 2. folders first
    for e in entries.iter().filter(|e| e.file_type().is_dir()) {
        let rel = e.path().strip_prefix(src).unwrap();
        if let Err(err) = fs::create_dir_all(dst.join(rel)) {
            fail(format!("{}: {}", e.path().display(), err));
        }
    }

    // 3. files in parallel, with a capped thread count
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    pool.install(|| {
        entries.par_iter().filter(|e| !e.file_type().is_dir()).for_each(|e| {
            if !e.file_type().is_file() {
                fail(format!("{}: link skipped", e.path().display()));
                return;
            }
            let rel = e.path().strip_prefix(src).unwrap();
            if let Err(err) = copy_file(e.path(), &dst.join(rel), p) {
                if err.kind() != io::ErrorKind::Interrupted {
                    fail(format!("{}: {}", e.path().display(), err));
                }
            }
        });
    });
    Ok(())
}
```

Save the block above as `src/engine.rs`. `src/main.rs` needs the `ctrlc` crate, so Ctrl+C sets the cancel flag instead of killing the program before it can clean up:

```rust
mod engine;

use std::{path::Path, process, sync::{atomic::Ordering, Arc}};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: fastcopy <source folder> <destination folder>");
        process::exit(2);
    }

    let p = Arc::new(engine::Progress::default());
    let flag = p.clone();
    ctrlc::set_handler(move || flag.cancel.store(true, Ordering::Relaxed))
        .expect("could not set Ctrl+C handler");

    if let Err(err) = engine::run_copy(Path::new(&args[1]), Path::new(&args[2]), 8, &p) {
        eprintln!("{err}");
        process::exit(1);
    }

    let failed = p.failed.lock().unwrap();
    for f in failed.iter() {
        eprintln!("failed: {f}");
    }
    println!(
        "copied {} of {} bytes, skipped {}, failed {}",
        p.copied_bytes.load(Ordering::Relaxed),
        p.total_bytes.load(Ordering::Relaxed),
        p.skipped.lock().unwrap().len(),
        failed.len()
    );
    if !failed.is_empty() || p.cancel.load(Ordering::Relaxed) {
        process::exit(1);
    }
}
```

In the UI version, run `run_copy` on a background thread and share `Progress` through an `Arc`.
