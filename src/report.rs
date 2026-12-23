//! Optional per-user, size-bounded reports. Never rotate by deleting existing files.
use crate::{Event, Progress, paths, win};
use std::{
    env, fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_REPORTS: usize = 10;

pub struct Report {
    pub path: PathBuf,
    writer: BufWriter<fs::File>,
    remaining: usize,
    truncated: bool,
}

impl Report {
    fn profile_base() -> io::Result<PathBuf> {
        let base = PathBuf::from(
            env::var_os("LOCALAPPDATA")
                .ok_or_else(|| io::Error::other("LOCALAPPDATA unavailable"))?,
        );
        if !base.is_absolute() {
            return Err(io::Error::other("invalid local profile directory"));
        }
        Ok(base)
    }

    fn create(dir: PathBuf, header: &str, job: &Progress) -> io::Result<Self> {
        if fs::read_dir(&dir)?.take(MAX_REPORTS).count() >= MAX_REPORTS {
            return Err(io::Error::other(format!(
                "report limit reached; review old reports in {}",
                dir.display()
            )));
        }
        if win::available(&dir)? < 1024 * 1024 * 1024 + MAX_BYTES as u64 {
            return Err(io::Error::other("low disk space for reports"));
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let path = dir.join(format!("job-{:032x}.txt", u128::from_le_bytes(bytes)));
        job.check()?;
        let writer = BufWriter::new(fs::File::create_new(&path)?);
        let mut report = Self {
            path,
            writer,
            remaining: MAX_BYTES - 4096,
            truncated: false,
        };
        report.line(&format!(
            "QuickCopy {:?}\n{header}",
            std::time::SystemTime::now()
        ))?;
        Ok(report)
    }

    pub fn open(src: &Path, dst: &Path, job: &Progress) -> io::Result<Self> {
        job.check()?;
        let base = Self::profile_base()?;
        let dir = paths::report_dir(src, dst, &base.join("QuickCopy/Reports"), job)?;
        Self::create(dir, &format!("Source {src:?}\nDestination {dst:?}"), job)
    }

    pub fn open_paste(items: &[PathBuf], destination: &Path, job: &Progress) -> io::Result<Self> {
        job.check()?;
        let plan = paths::validate_paste(items, destination)?;
        let base = Self::profile_base()?;
        let dir = paths::paste_report_dir(&plan, &base.join("QuickCopy/Reports"), job)?;
        let header = format!(
            "Sources {:?}\nDestination {:?}",
            plan.sources().collect::<Vec<_>>(),
            plan.destination
        );
        Self::create(dir, &header, job)
    }

    pub fn record(&mut self, event: Event<'_>, job: &Progress) -> io::Result<()> {
        if self.truncated {
            return Ok(());
        }
        self.line(&match event {
            Event::ScanComplete => format!(
                "Scanned {} files",
                job.scanned.load(std::sync::atomic::Ordering::Relaxed)
            ),
            Event::Copied(path, bytes) => format!("Copied {bytes} bytes {path:?}"),
            Event::Skipped(path, reason) => format!("Skipped {path:?}: {reason}"),
        })
    }

    pub fn line(&mut self, message: &str) -> io::Result<()> {
        if self.truncated {
            return Ok(());
        }
        if message.len() >= self.remaining {
            self.truncated = true;
            return writeln!(self.writer, "Report truncated at size limit.");
        }
        writeln!(self.writer, "{message}")?;
        self.remaining -= message.len() + 1;
        Ok(())
    }

    pub fn finish(mut self, summary: &str) -> io::Result<bool> {
        if summary.len() > 2047 {
            return Err(io::Error::other("report summary too long"));
        }
        writeln!(self.writer, "{summary}")?;
        self.writer.flush()?;
        Ok(self.truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_report_still_has_summary() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        let mut report = Report {
            writer: BufWriter::new(fs::File::create_new(&path)?),
            remaining: 12,
            truncated: false,
            path: path.clone(),
        };
        report.line("one")?;
        report.line("too long to fit")?;
        report.line("two")?;
        assert!(report.finish("summary")?);
        assert_eq!(
            fs::read_to_string(path)?,
            "one\nReport truncated at size limit.\nsummary\n"
        );
        Ok(())
    }
}
