use crate::{
    Event, Inventory, Progress,
    paths::{self, Roots},
    transfer::{self, Outcome},
    walk,
};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, atomic::Ordering::Relaxed, mpsc},
    thread,
};

struct Task {
    src: PathBuf,
    dst: PathBuf,
}

struct ResultItem {
    src: PathBuf,
    outcome: io::Result<Outcome>,
    processed: bool,
}

/// Bounded work queue. Workers wait on a condition variable without holding
/// the queue lock, so any number of workers can wait for tasks concurrently.
struct WorkQueue {
    state: Mutex<QueueState>,
    not_empty: Condvar,
    not_full: Condvar,
    limit: usize,
}

struct QueueState {
    tasks: VecDeque<Task>,
    closed: bool,
}

impl WorkQueue {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(QueueState {
                tasks: VecDeque::new(),
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            limit,
        }
    }

    fn push(&self, task: Task) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.tasks.len() >= self.limit && !state.closed {
            state = self
                .not_full
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if state.closed {
            return Err(io::Error::other("worker queue closed"));
        }
        state.tasks.push_back(task);
        self.not_empty.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<Task> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(task) = state.tasks.pop_front() {
                self.not_full.notify_one();
                return Some(task);
            }
            if state.closed {
                return None;
            }
            state = self
                .not_empty
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

fn execute(task: Task, job: &Progress, verify: bool) -> ResultItem {
    let Task { src, dst } = task;
    let outcome = transfer::file(&src, &dst, verify, job).map_err(|err| {
        if !(job.stopping() && err.kind() == io::ErrorKind::Interrupted) {
            job.failed.fetch_add(1, Relaxed);
            job.stop.store(true, Relaxed);
        }
        io::Error::new(
            err.kind(),
            format!("{} -> {}: {err}", src.display(), dst.display()),
        )
    });
    ResultItem {
        src,
        outcome,
        processed: true,
    }
}

fn record(src: &Path, outcome: Outcome, job: &Progress, notify: &mut impl FnMut(Event<'_>)) {
    match outcome {
        Outcome::Copied(bytes) => {
            job.committed.fetch_add(bytes, Relaxed);
            job.copied.fetch_add(1, Relaxed);
            notify(Event::Copied(src, bytes));
        }
        Outcome::Skipped(reason) => {
            job.skipped.fetch_add(1, Relaxed);
            notify(Event::Skipped(src, reason));
        }
    }
}

fn relative_path<'a>(roots: &Roots, src: &'a Path) -> io::Result<&'a Path> {
    if roots.directory {
        src.strip_prefix(&roots.source).map_err(io::Error::other)
    } else {
        Ok(Path::new(
            src.file_name()
                .ok_or_else(|| io::Error::other("missing filename"))?,
        ))
    }
}

fn copy_tree_inline(
    roots: &Roots,
    job: &Progress,
    verify: bool,
    notify: &mut (impl FnMut(Event<'_>) + Send),
) -> io::Result<Inventory> {
    walk(roots, job, |src, meta| {
        if let Some(reason) = paths::unsupported(meta) {
            if !meta.is_dir() {
                job.processed.fetch_add(1, Relaxed);
            }
            record(src, Outcome::Skipped(reason), job, notify);
            return Ok(());
        }
        let dst = roots.destination.join(relative_path(roots, src)?);
        if meta.is_dir() {
            return paths::create_dirs(&dst, job);
        }
        let task = Task {
            src: src.to_owned(),
            dst,
        };
        let outcome = execute(task, job, verify).outcome?;
        job.processed.fetch_add(1, Relaxed);
        record(src, outcome, job, notify);
        Ok(())
    })
}

pub(super) fn copy_tree(
    roots: &Roots,
    job: &Progress,
    verify: bool,
    notify: &mut (impl FnMut(Event<'_>) + Send),
) -> io::Result<Inventory> {
    let count = if roots.directory {
        job.extra_workers + 1
    } else {
        1
    };
    if count == 1 {
        return copy_tree_inline(roots, job, verify, notify);
    }
    let limit = count * 4;
    let queue = WorkQueue::new(limit);
    let (completed, results) = mpsc::sync_channel::<ResultItem>(limit);
    thread::scope(|scope| {
        for _ in 0..count {
            let queue = &queue;
            let completed = completed.clone();
            if let Err(err) = thread::Builder::new().spawn_scoped(scope, move || {
                while let Some(task) = queue.pop() {
                    if completed.send(execute(task, job, verify)).is_err() {
                        break;
                    }
                }
            }) {
                queue.close();
                return Err(io::Error::other(format!(
                    "could not start copy worker: {err}"
                )));
            }
        }
        let collector = match thread::Builder::new().spawn_scoped(scope, move || {
            let mut first_error: Option<io::Error> = None;
            while let Ok(item) = results.recv() {
                match item.outcome {
                    Ok(outcome) => {
                        if item.processed {
                            job.processed.fetch_add(1, Relaxed);
                        }
                        record(&item.src, outcome, job, notify);
                    }
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
            first_error
        }) {
            Ok(handle) => handle,
            Err(err) => {
                queue.close();
                return Err(io::Error::other(format!(
                    "could not start result collector: {err}"
                )));
            }
        };
        let result = walk(roots, job, |src, meta| {
            if let Some(reason) = paths::unsupported(meta) {
                completed
                    .send(ResultItem {
                        src: src.to_owned(),
                        outcome: Ok(Outcome::Skipped(reason)),
                        processed: !meta.is_dir(),
                    })
                    .map_err(|_| io::Error::other("result collector closed"))?;
                return Ok(());
            }
            let dst = roots.destination.join(relative_path(roots, src)?);
            if meta.is_dir() {
                return paths::create_dirs(&dst, job);
            }
            job.check()?;
            queue.push(Task {
                src: src.to_owned(),
                dst,
            })
        });
        if result.is_err() {
            job.stop.store(true, Relaxed);
        }
        queue.close();
        drop(completed);
        let collector_error = collector
            .join()
            .map_err(|_| io::Error::other("result collector panicked"))?;
        match (result, collector_error) {
            (Err(first), Some(second)) if first.kind() != io::ErrorKind::Interrupted => {
                if second.kind() == io::ErrorKind::Interrupted {
                    Err(first)
                } else {
                    Err(io::Error::new(first.kind(), format!("{first}; {second}")))
                }
            }
            (Err(_), Some(second)) => Err(second),
            (Err(first), None) => Err(first),
            (Ok(_), Some(second)) => Err(second),
            (Ok(inventory), None) => Ok(inventory),
        }
    })
}
