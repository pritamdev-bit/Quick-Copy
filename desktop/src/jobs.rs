use quickcopy::{Event, Progress, Report, Status, run_paste};
use serde::Serialize;
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::Instant,
};

pub const DEFAULT_WORKERS: usize = 8;

pub type FinishHook = Arc<dyn Fn(u64) + Send + Sync>;

#[derive(Clone, Serialize)]
pub struct Notice {
    kind: &'static str,
    title: String,
    message: String,
    items: Vec<String>,
}

impl Notice {
    pub fn new(kind: &'static str, title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            message: message.into(),
            items: Vec::new(),
        }
    }

    pub fn error(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new("error", title, message)
    }

    pub fn warning(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new("warning", title, message)
    }

    pub fn with_items(mut self, items: Vec<String>) -> Self {
        self.items = items;
        self
    }
}

#[derive(Clone, Debug)]
pub struct PreSkip {
    pub path: String,
    pub reason: String,
}

impl PreSkip {
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reason: reason.into(),
        }
    }

    fn detail(&self) -> String {
        format!("{}: {}", self.path, self.reason)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    Busy,
    Rejected(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("A QuickCopy job is already running."),
            Self::Rejected(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for StartError {}

pub struct Controller {
    revision: u64,
    next_id: u64,
    verify: bool,
    report: bool,
    workers: usize,
    job: Option<Arc<Job>>,
    notice: Option<Notice>,
    on_finish: Option<FinishHook>,
}

pub struct Job {
    id: u64,
    items: Vec<PathBuf>,
    destination: PathBuf,
    origin: Option<isize>,
    verify: bool,
    report: bool,
    skipped: Vec<PreSkip>,
    started: Instant,
    progress: Progress,
    finish: Mutex<Option<Finish>>,
    done: Condvar,
    pending_hide: AtomicBool,
    finish_handled: AtomicBool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct JobFinished {
    pub hide: bool,
    pub reveal: Option<RevealTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevealTarget {
    pub destination: PathBuf,
    pub items: Vec<PathBuf>,
    pub origin: Option<isize>,
}

#[derive(Clone, Serialize, Default)]
struct Finish {
    status: String,
    elapsed: f64,
    error: Option<String>,
    skipped_paths: Vec<String>,
    report: Option<String>,
    warning: Option<String>,
}

#[derive(Serialize)]
pub struct View {
    revision: u64,
    verify: bool,
    report: bool,
    workers: usize,
    notice: Option<Notice>,
    job: Option<Snapshot>,
}

#[derive(Serialize)]
struct Snapshot {
    id: u64,
    items: Vec<String>,
    destination: String,
    verify: bool,
    report: bool,
    elapsed: f64,
    scanning: bool,
    cancelling: bool,
    scanned: u64,
    estimate: u64,
    processed: u64,
    transferred: u64,
    copied: u64,
    committed: u64,
    skipped: u64,
    failed: u64,
    finish: Option<Finish>,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new(DEFAULT_WORKERS)
    }
}

impl Controller {
    pub fn new(workers: usize) -> Self {
        Self {
            revision: 0,
            next_id: 0,
            verify: false,
            report: false,
            workers,
            job: None,
            notice: None,
            on_finish: None,
        }
    }

    pub fn set_on_finish(&mut self, hook: FinishHook) {
        self.on_finish = Some(hook);
    }

    fn active(&self) -> Option<&Job> {
        self.job
            .as_deref()
            .filter(|job| job.finish.lock().unwrap().is_none())
    }

    pub fn is_busy(&self) -> bool {
        self.active().is_some()
    }

    pub fn toggle_verify(&mut self) -> bool {
        self.verify = !self.verify;
        self.revision = self.revision.wrapping_add(1);
        self.verify
    }

    pub fn toggle_report(&mut self) -> bool {
        self.report = !self.report;
        self.revision = self.revision.wrapping_add(1);
        self.report
    }

    pub fn show_notice(&mut self, notice: Notice) {
        if self.is_busy() {
            return;
        }
        self.job = None;
        self.notice = Some(notice);
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn clear_notice(&mut self) {
        if self.notice.take().is_some() {
            if !self.is_busy() {
                self.job = None;
            }
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// A fully supported "Copy with QuickCopy" replaces any stale notice. The
    /// caller hides the window when this returns true so an old notice is not
    /// left on screen while the copy stays silent.
    pub fn clear_notice_for_hidden_copy(&mut self) -> bool {
        let had_notice = self.notice.is_some();
        self.clear_notice();
        had_notice
    }

    pub fn start_paste(
        &mut self,
        items: &[PathBuf],
        destination: &Path,
        origin: Option<isize>,
        skipped: Vec<PreSkip>,
    ) -> Result<View, StartError> {
        if self.is_busy() {
            return Err(StartError::Busy);
        }
        if items.is_empty() {
            return Err(StartError::Rejected("No files or folders to paste.".into()));
        }
        let progress = Progress::default()
            .with_workers(self.workers)
            .map_err(|err| StartError::Rejected(err.to_string()))?;
        self.next_id = self.next_id.wrapping_add(1);
        let job = Arc::new(Job {
            id: self.next_id,
            items: items.to_vec(),
            destination: destination.to_path_buf(),
            origin,
            verify: self.verify,
            report: self.report,
            skipped,
            started: Instant::now(),
            progress,
            finish: Mutex::new(None),
            done: Condvar::new(),
            pending_hide: AtomicBool::new(false),
            finish_handled: AtomicBool::new(false),
        });
        let worker = job.clone();
        let finish_hook = self.on_finish.clone();
        thread::Builder::new()
            .name("quickcopy-paste".into())
            .spawn(move || {
                let finish = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run()))
                    .unwrap_or_else(|_| Finish {
                        status: "Failed".into(),
                        elapsed: worker.started.elapsed().as_secs_f64(),
                        error: Some(
                            "Copy worker stopped unexpectedly. Check the destination for incomplete files."
                                .into(),
                        ),
                        skipped_paths: worker
                            .skipped
                            .iter()
                            .take(10)
                            .map(PreSkip::detail)
                            .collect(),
                        ..Finish::default()
                    });
                *worker.finish.lock().unwrap() = Some(finish);
                worker.done.notify_all();
                if let Some(hook) = finish_hook {
                    hook(worker.id);
                }
            })
            .map_err(|err| StartError::Rejected(format!("Could not start copy worker: {err}")))?;
        self.job = Some(job);
        self.notice = None;
        self.revision = self.revision.wrapping_add(1);
        self.view(None).map_err(StartError::Rejected)
    }

    pub fn cancel(&self, id: u64) -> Result<(), String> {
        let job = self
            .active()
            .filter(|job| job.id == id)
            .ok_or("No matching active job.")?;
        job.progress.cancel();
        Ok(())
    }

    pub fn cancel_for_exit(&mut self) -> Option<Arc<Job>> {
        let job = self
            .job
            .as_ref()
            .filter(|job| job.finish.lock().unwrap().is_none())?
            .clone();
        job.progress.cancel();
        Some(job)
    }

    /// A close request during an active job cancels it and asks the finish hook
    /// to hide the window once the workers have settled.
    pub fn close_requested(&mut self) -> bool {
        let Some(job) = self
            .job
            .as_ref()
            .filter(|job| job.finish.lock().unwrap().is_none())
        else {
            return false;
        };
        job.progress.cancel();
        job.pending_hide.store(true, Relaxed);
        true
    }

    /// Called once when a job's worker has published its result. A completed
    /// paste hides the window and asks the caller to reveal the pasted items in
    /// Explorer. A close request during an active job still hides once workers
    /// settle, but does not reveal anything.
    pub fn job_finished(&mut self, job_id: u64) -> JobFinished {
        let Some(job) = self.job.as_ref().filter(|job| job.id == job_id) else {
            return JobFinished::default();
        };
        if job.finish_handled.swap(true, Relaxed) {
            return JobFinished::default();
        }
        let pending_hide = job.pending_hide.swap(false, Relaxed);
        let completed = job
            .finish
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|finish| finish.status == "Completed");
        let reveal = (completed && !pending_hide).then(|| RevealTarget {
            destination: job.destination.clone(),
            items: job.items.clone(),
            origin: job.origin,
        });
        JobFinished {
            hide: pending_hide || completed,
            reveal,
        }
    }

    pub fn view(&self, id: Option<u64>) -> Result<View, String> {
        if let Some(id) = id
            && self.job.as_ref().is_none_or(|job| job.id != id)
        {
            return Err("Stale job ID.".into());
        }
        Ok(View {
            revision: self.revision,
            verify: self.verify,
            report: self.report,
            workers: self.workers,
            notice: self.notice.clone(),
            job: self.job.as_ref().map(|job| job.snapshot()),
        })
    }
}

impl Job {
    fn snapshot(&self) -> Snapshot {
        let p = &self.progress;
        let finish = self.finish.lock().unwrap().clone();
        Snapshot {
            id: self.id,
            items: self
                .items
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            destination: self.destination.display().to_string(),
            verify: self.verify,
            report: self.report,
            elapsed: finish.as_ref().map_or_else(
                || self.started.elapsed().as_secs_f64(),
                |finish| finish.elapsed,
            ),
            scanning: p.scanning(),
            cancelling: p.cancelled(),
            scanned: p.scanned.load(Relaxed),
            estimate: p.estimated_bytes.load(Relaxed),
            processed: p.processed.load(Relaxed),
            transferred: p.transferred(),
            copied: p.copied.load(Relaxed),
            committed: p.committed.load(Relaxed),
            skipped: p
                .skipped
                .load(Relaxed)
                .saturating_add(self.skipped.len() as u64),
            failed: p.failed.load(Relaxed),
            finish,
        }
    }

    fn run(&self) -> Finish {
        let p = &self.progress;
        let pre_skipped = self.skipped.len() as u64;
        let mut finish = Finish {
            skipped_paths: self.skipped.iter().take(10).map(PreSkip::detail).collect(),
            ..Finish::default()
        };
        let mut report = None;
        let result = run_paste(&self.items, &self.destination, self.verify, p, |event| {
            match event {
                Event::ScanComplete if self.report => {
                    match Report::open_paste(&self.items, &self.destination, p) {
                        Ok(mut log) => {
                            finish.report = Some(log.path.display().to_string());
                            for skip in &self.skipped {
                                if let Err(err) = log.line(&format!(
                                    "Skipped clipboard item {}: {}",
                                    skip.path, skip.reason
                                )) {
                                    finish.warning = Some(format!("Incomplete report: {err}"));
                                    break;
                                }
                            }
                            if finish.warning.is_none() {
                                report = Some(log);
                            }
                        }
                        Err(err) => finish.warning = Some(format!("Report unavailable: {err}")),
                    }
                }
                Event::Skipped(path, reason) if finish.skipped_paths.len() < 10 => {
                    finish
                        .skipped_paths
                        .push(format!("{}: {reason}", path.display()));
                }
                _ => {}
            }
            if let Some(log) = &mut report
                && let Err(err) = log.record(event, p)
            {
                finish.warning = Some(format!("Incomplete report: {err}"));
                report = None;
            }
        });
        let status = p.status(&result);
        finish.status = format!("{status:?}");
        if let Err(err) = result
            && status != Status::Cancelled
        {
            finish.error = Some(err.to_string());
        }
        if let Some(mut log) = report {
            if let Some(error) = &finish.error
                && let Err(err) = log.line(&format!("Stopped: {error}"))
            {
                finish.warning = Some(format!("Incomplete report: {err}"));
            }
            let skipped = p.skipped.load(Relaxed).saturating_add(pre_skipped);
            let summary = format!(
                "{status:?}: {} copied, {} bytes committed, {skipped} skipped, {} file failures, {} bytes transferred",
                p.copied.load(Relaxed),
                p.committed.load(Relaxed),
                p.failed.load(Relaxed),
                p.transferred()
            );
            match log.finish(&summary) {
                Ok(true) => finish.warning = Some("Report truncated at 4 MiB.".into()),
                Err(err) => finish.warning = Some(format!("Incomplete report: {err}")),
                Ok(false) => {}
            }
        }
        finish.elapsed = self.started.elapsed().as_secs_f64();
        finish
    }

    pub fn wait_finished(&self) {
        let mut finish = self.finish.lock().unwrap();
        while finish.is_none() {
            finish = self.done.wait(finish).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path, time::Duration};

    fn setup(root: &Path) -> (PathBuf, PathBuf) {
        let src = root.join("src");
        let dst = root.join("out");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        (src, dst)
    }

    fn wait(app: &Controller) -> Snapshot {
        let started = Instant::now();
        loop {
            let snapshot = app.view(None).unwrap().job.unwrap();
            if snapshot.finish.is_some() {
                return snapshot;
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "copy did not finish"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn busy_invalid_and_empty_jobs_are_rejected_without_replacing_state() {
        let temp = tempfile::tempdir().unwrap();
        let (src, dst) = setup(temp.path());
        let note = src.join("note.txt");
        fs::write(&note, b"hello").unwrap();

        let mut invalid = Controller::new(0);
        assert!(matches!(
            invalid.start_paste(std::slice::from_ref(&note), &dst, None, Vec::new()),
            Err(StartError::Rejected(_))
        ));
        assert!(invalid.view(None).unwrap().job.is_none());

        let mut app = Controller::new(2);
        assert!(matches!(
            app.start_paste(&[], &dst, None, Vec::new()),
            Err(StartError::Rejected(_))
        ));
        let view = app
            .start_paste(std::slice::from_ref(&note), &dst, None, Vec::new())
            .unwrap();
        let id = view.job.unwrap().id;
        assert!(matches!(
            app.start_paste(std::slice::from_ref(&note), &dst, None, Vec::new()),
            Err(StartError::Busy)
        ));
        assert_eq!(app.view(None).unwrap().job.unwrap().id, id);
        let done = wait(&app);
        assert_eq!(done.finish.unwrap().status, "Completed");
        assert_eq!(fs::read(dst.join("note.txt")).unwrap(), b"hello");
    }

    #[test]
    fn paste_keeps_top_level_names_and_counts_pre_skipped_items() {
        let temp = tempfile::tempdir().unwrap();
        let (src, dst) = setup(temp.path());
        fs::create_dir(src.join("folder")).unwrap();
        fs::write(src.join("folder/new.txt"), b"new").unwrap();
        fs::create_dir_all(dst.join("folder")).unwrap();
        fs::write(dst.join("folder/new.txt"), b"old").unwrap();
        let items = vec![src.join("note.txt"), src.join("folder")];
        fs::write(&items[0], b"note").unwrap();
        fs::write(dst.join("note.txt"), b"keep").unwrap();

        let mut app = Controller::default();
        app.show_notice(Notice::error("Old", "Notice"));
        app.start_paste(
            &items,
            &dst,
            None,
            vec![PreSkip::new("C:\\bad", "reparse point")],
        )
        .unwrap();
        assert!(app.view(None).unwrap().notice.is_none());
        let done = wait(&app);
        let finish = done.finish.unwrap();
        assert_eq!(finish.status, "Completed");
        assert_eq!((done.copied, done.skipped, done.failed), (0, 3, 0));
        assert_eq!(done.committed, 0);
        assert_eq!(finish.skipped_paths.len(), 3);
        assert!(finish.skipped_paths[0].contains("C:\\bad: reparse point"));
        assert_eq!(fs::read(dst.join("note.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(dst.join("folder/new.txt")).unwrap(), b"old");

        let mut second = Controller::default();
        fs::remove_file(dst.join("note.txt")).unwrap();
        second.start_paste(&items, &dst, None, Vec::new()).unwrap();
        let done = wait(&second);
        assert_eq!(done.copied, 1);
        assert_eq!(done.skipped, 1);
        assert_eq!(fs::read(dst.join("note.txt")).unwrap(), b"note");
    }

    #[test]
    fn completed_jobs_hide_and_reveal_top_level_destination_items() {
        let temp = tempfile::tempdir().unwrap();
        let (src, dst) = setup(temp.path());
        let file = src.join("note.txt");
        fs::write(&file, b"hello").unwrap();
        let folder = src.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside.txt"), b"inside").unwrap();
        let items = vec![file, folder];

        let mut app = Controller::default();
        app.start_paste(&items, &dst, Some(77), Vec::new()).unwrap();
        let done = wait(&app);
        assert_eq!(done.finish.as_ref().unwrap().status, "Completed");
        let finished = app.job_finished(done.id);
        assert!(finished.hide);
        let reveal = finished.reveal.unwrap();
        assert_eq!(reveal.destination, dst);
        assert_eq!(reveal.items, items);
        assert_eq!(reveal.origin, Some(77));
        assert_eq!(app.job_finished(done.id), JobFinished::default());
    }

    #[test]
    fn cancelled_jobs_keep_the_window_and_do_not_reveal() {
        let mut app = Controller {
            job: Some(Arc::new(Job {
                id: 9,
                items: vec![PathBuf::from(r"C:\data\file.txt")],
                destination: PathBuf::from(r"C:\out"),
                origin: None,
                verify: false,
                report: false,
                skipped: Vec::new(),
                started: Instant::now(),
                progress: Progress::default(),
                finish: Mutex::new(Some(Finish {
                    status: "Cancelled".into(),
                    ..Finish::default()
                })),
                done: Condvar::new(),
                pending_hide: AtomicBool::new(false),
                finish_handled: AtomicBool::new(false),
            })),
            ..Controller::default()
        };
        assert_eq!(app.job_finished(9), JobFinished::default());
    }

    #[test]
    fn preflight_overlap_fails_as_a_job_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        let (src, _) = setup(temp.path());
        let folder = src.join("folder");
        let inside = folder.join("out");
        fs::create_dir_all(&inside).unwrap();
        fs::write(folder.join("file.txt"), b"data").unwrap();

        let mut app = Controller::default();
        app.start_paste(std::slice::from_ref(&folder), &inside, None, Vec::new())
            .unwrap();
        let done = wait(&app);
        let finish = done.finish.unwrap();
        assert_eq!(finish.status, "Failed");
        assert!(finish.error.unwrap().contains("Cannot paste"));
        assert_eq!(done.transferred, 0);
        assert!(!inside.join("folder").exists());
    }

    #[test]
    fn close_requests_cancel_and_hide_only_their_own_job_when_finished() {
        let mut app = Controller {
            job: Some(Arc::new(Job {
                id: 7,
                items: vec![PathBuf::from(r"C:\data\file.txt")],
                destination: PathBuf::from(r"C:\out"),
                origin: None,
                verify: false,
                report: false,
                skipped: Vec::new(),
                started: Instant::now(),
                progress: Progress::default(),
                finish: Mutex::new(None),
                done: Condvar::new(),
                pending_hide: AtomicBool::new(false),
                finish_handled: AtomicBool::new(false),
            })),
            ..Controller::default()
        };
        assert_eq!(app.cancel(8), Err("No matching active job.".into()));
        assert!(app.close_requested());
        assert!(app.job.as_ref().unwrap().progress.cancelled());
        assert!(app.close_requested());
        assert_eq!(app.job_finished(6), JobFinished::default());
        let finished = app.job_finished(7);
        assert!(finished.hide);
        assert!(finished.reveal.is_none());
        assert_eq!(app.job_finished(7), JobFinished::default());
        *app.job.as_ref().unwrap().finish.lock().unwrap() = Some(Finish::default());
        assert!(!app.close_requested());
        assert!(app.cancel(7).is_err());
    }

    #[test]
    fn cancelled_workers_settle_without_writing() {
        let temp = tempfile::tempdir().unwrap();
        let (src, dst) = setup(temp.path());
        let folder = src.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("one.bin"), vec![7u8; 1024 * 1024]).unwrap();
        let progress = Progress::default().with_workers(2).unwrap();
        progress.cancel();
        let job = Job {
            id: 1,
            items: vec![folder],
            destination: dst.clone(),
            origin: None,
            verify: true,
            report: false,
            skipped: vec![PreSkip::new("x", "unsupported")],
            started: Instant::now(),
            progress,
            finish: Mutex::new(None),
            done: Condvar::new(),
            pending_hide: AtomicBool::new(false),
            finish_handled: AtomicBool::new(false),
        };
        let finish = job.run();
        assert_eq!(finish.status, "Cancelled");
        assert_eq!(finish.skipped_paths.len(), 1);
        assert_eq!(job.progress.transferred(), 0);
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 0);
    }

    #[test]
    fn notice_replacement_and_tray_settings_update_the_view() {
        let mut app = Controller::default();
        assert!(!app.view(None).unwrap().verify);
        assert!(app.toggle_verify());
        assert!(app.toggle_report());
        let view = app.view(None).unwrap();
        assert!(view.verify && view.report);
        assert_eq!(view.workers, DEFAULT_WORKERS);
        app.show_notice(Notice::warning("Partial", "One item left out"));
        app.clear_notice();
        let view = app.view(None).unwrap();
        assert!(view.notice.is_none());
        assert!(view.job.is_none());
    }
}
