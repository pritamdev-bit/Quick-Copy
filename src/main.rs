use quickcopy::{Event, Progress, Report, Status};
use std::{
    env,
    io::IsTerminal,
    path::Path,
    process::ExitCode,
    sync::{Arc, atomic::Ordering::Relaxed, mpsc},
    thread,
    time::{Duration, Instant},
};

const USAGE: &str =
    "Usage: quickcopy <source> <destination-folder> [--workers N] [--verify] [--report] [--profile]
Copies a file or the contents of a folder. Existing files are skipped.
The source must exist. Missing destination folders are created automatically.
--workers  Copy up to N files concurrently (1-16, default 1).
--verify   Check all data streams before the final rename.
--report   Save a local report containing paths under %LOCALAPPDATA%\\QuickCopy\\Reports.
--profile  Print a breakdown of time spent copying.
Trusted fixed local NTFS folders only. New files inherit destination permissions.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args
        .iter()
        .take(2)
        .any(|arg| arg.to_string_lossy().starts_with("--"))
    {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if args.len() < 2 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let (mut verify, mut profile, mut save) = (false, false, false);
    let mut workers = 1;
    let mut options = args[2..].iter();
    while let Some(flag) = options.next() {
        match flag.to_str() {
            Some("--verify") => verify = true,
            Some("--profile") => profile = true,
            Some("--report") => save = true,
            Some("--workers") => {
                workers = options
                    .next()
                    .and_then(|n| n.to_str()?.parse().ok())
                    .unwrap_or(0);
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let job = match Progress::with_profiling(profile).with_workers(workers) {
        Ok(job) => Arc::new(job),
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    let signal = job.clone();
    if let Err(e) = ctrlc::set_handler(move || signal.cancel()) {
        eprintln!("Could not install cancellation handler: {e}");
        return ExitCode::FAILURE;
    }
    let interactive = std::io::stderr().is_terminal();
    let (done, wait) = mpsc::channel::<()>();
    let ticker = interactive.then(|| {
        let progress = job.clone();
        thread::spawn(move || {
            let mut last = Instant::now();
            let mut bytes = 0;
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                wait.recv_timeout(Duration::from_millis(250))
            {
                let total = progress.transferred();
                let rate = (total - bytes) as f64 / last.elapsed().as_secs_f64() / 1_000_000.0;
                let planned = progress.scanned.load(Relaxed);
                if progress.cancelled() {
                    eprint!("\rCancelling…                                               ");
                } else if progress.scanning() {
                    eprint!("\rScanning: {planned} files found                            ");
                } else {
                    let done = progress.processed.load(Relaxed);
                    eprint!("\rCopying: {done}/{planned} files processed, {rate:.1} MB/s transferred        ");
                }
                bytes = total;
                last = Instant::now();
            }
        })
    });
    let start = Instant::now();
    let (src, dst) = (Path::new(&args[0]), Path::new(&args[1]));
    let mut report = None;
    let result = quickcopy::run(src, dst, verify, &job, |event| {
        match event {
            Event::ScanComplete => {
                let count = job.scanned.load(Relaxed);
                let estimate = job.estimated_bytes.load(Relaxed);
                eprintln!(
                    "\rScanned {count} files, estimated {estimate} bytes excluding named streams."
                );
                eprintln!("New files inherit destination permissions. Press Ctrl+C to cancel.");
                if save {
                    match Report::open(src, dst, &job) {
                        Ok(log) => {
                            eprintln!("Report: {}", log.path.display());
                            report = Some(log);
                        }
                        Err(err) => eprintln!("Warning: report unavailable: {err}"),
                    }
                }
            }
            Event::Skipped(path, reason) => {
                eprintln!(
                    "{}Skipped {}: {reason}",
                    if interactive { "\r\n" } else { "" },
                    path.display()
                );
            }
            Event::Copied(..) => {}
        }
        if let Some(log) = report.as_mut()
            && let Err(err) = log.record(event, &job)
        {
            eprintln!("Warning: report write failed: {err}");
            report = None;
        }
    });
    drop(done);
    if let Some(ticker) = ticker {
        let _ = ticker.join();
        eprintln!();
    }
    if profile {
        eprintln!("Elapsed: {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
        for (stage, ms) in job.profile.stages_ms() {
            eprintln!("{stage}: {ms:.2} ms");
        }
    }
    let status = job.status(&result);
    let code = match status {
        Status::Completed => 0,
        Status::Cancelled => 130,
        Status::Partial | Status::Failed => 1,
    };
    if let Err(err) = &result {
        if job.scanning() {
            eprintln!("{status:?} before copying: {err}");
            return ExitCode::from(code);
        }
        eprintln!("{err}");
    }
    let summary = format!(
        "{status:?}: {} files copied, {} bytes committed, {} skipped, {} file failures, {} bytes transferred",
        job.copied.load(Relaxed),
        job.committed.load(Relaxed),
        job.skipped.load(Relaxed),
        job.failed.load(Relaxed),
        job.transferred(),
    );
    if let Some(mut log) = report {
        if let Err(err) = result
            && let Err(e) = log.line(&format!("Stopped: {err}"))
        {
            eprintln!("Warning: report write failed: {e}");
        }
        match log.finish(&summary) {
            Ok(true) => eprintln!("Warning: report truncated at 4 MiB."),
            Err(e) => eprintln!("Warning: report write failed: {e}"),
            Ok(false) => {}
        }
    }
    println!("{summary}");
    ExitCode::from(code)
}
