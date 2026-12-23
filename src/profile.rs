use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

#[derive(Default)]
pub struct Profile {
    pub(crate) scan: AtomicU64,
    pub(crate) paths: AtomicU64,
    pub(crate) source: AtomicU64,
    pub(crate) streams: AtomicU64,
    pub(crate) staging: AtomicU64,
    pub(crate) copy: AtomicU64,
    pub(crate) recheck: AtomicU64,
    pub(crate) verify: AtomicU64,
    pub(crate) commit: AtomicU64,
}

impl Profile {
    pub fn stages_ms(&self) -> [(&'static str, f64); 9] {
        [
            ("scan", &self.scan),
            ("initial path checks", &self.paths),
            ("source open and ID", &self.source),
            ("streams and free space", &self.streams),
            ("staging path checks", &self.staging),
            ("CopyFileExW", &self.copy),
            ("pre-commit checks", &self.recheck),
            ("verification", &self.verify),
            ("MoveFileExW", &self.commit),
        ]
        .map(|(label, ns)| (label, ns.load(Relaxed) as f64 / 1_000_000.0))
    }
}

pub(crate) struct Timer(Option<Instant>);

impl Timer {
    pub(crate) fn start(enabled: bool) -> Self {
        Self(enabled.then(Instant::now))
    }

    pub(crate) fn split(&mut self, counter: &AtomicU64) {
        if let Some(start) = &mut self.0 {
            let now = Instant::now();
            counter.fetch_add(now.duration_since(*start).as_nanos() as u64, Relaxed);
            *start = now;
        }
    }
}
