//! handy — extract and compress archives with one command.
//!
//! The engine is synchronous. Callers share an [`Arc<Progress>`] with it and poll the
//! counters from another thread; cancelling flips a flag that the next read observes.

pub mod codec;
pub mod compress;
pub mod external;
pub mod extract;
pub mod format;
pub mod list;
pub mod mcp;
pub mod split;
pub mod tui;

use std::fmt;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Stable error codes. Agents and scripts key off these, so never rename one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    MissingBinary,
    UnsupportedInput,
    BadRequest,
    IoError,
    PermissionDenied,
    NotFound,
    Aborted,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::MissingBinary => "MISSING_BINARY",
            Code::UnsupportedInput => "UNSUPPORTED_INPUT",
            Code::BadRequest => "BAD_REQUEST",
            Code::IoError => "IO_ERROR",
            Code::PermissionDenied => "PERMISSION_DENIED",
            Code::NotFound => "NOT_FOUND",
            Code::Aborted => "ABORTED",
        }
    }

    /// Process exit code: 1 = the request itself is wrong, 2 = it failed while running.
    pub fn exit_code(self) -> i32 {
        match self {
            Code::MissingBinary | Code::UnsupportedInput | Code::BadRequest => 1,
            _ => 2,
        }
    }
}

#[derive(Debug)]
pub struct Error {
    pub code: Code,
    pub message: String,
    pub detail: Option<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Classify an I/O error, keeping `context` (usually the path) in the message.
    pub fn io(context: impl fmt::Display, err: io::Error) -> Self {
        let code = if is_aborted(&err) {
            Code::Aborted
        } else {
            match err.kind() {
                io::ErrorKind::NotFound => Code::NotFound,
                io::ErrorKind::PermissionDenied => Code::PermissionDenied,
                _ => Code::IoError,
            }
        };
        if code == Code::Aborted {
            return Error::new(code, "cancelled");
        }
        Error::new(code, format!("{context}: {err}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)?;
        if let Some(d) = &self.detail {
            write!(f, " ({d})")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

/// Marker carried inside the io::Error a cancelled read returns. Deliberately not
/// `ErrorKind::Interrupted`: `io::copy` and `read_exact` retry those.
#[derive(Debug)]
struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

pub fn cancelled_error() -> io::Error {
    io::Error::other(Cancelled)
}

pub fn is_aborted(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<Cancelled>())
}

/// Live state of one job, shared between the engine and whoever renders it.
#[derive(Default)]
pub struct Progress {
    /// Bytes consumed so far: compressed input on extract, source bytes on compress.
    pub done: AtomicU64,
    /// Expected value of `done` at completion (0 = unknown).
    pub total: AtomicU64,
    /// Entries written or packed so far.
    pub entries: AtomicU64,
    cancel: AtomicBool,
    item: Mutex<String>,
    warnings: Mutex<Vec<String>>,
}

impl Progress {
    pub fn new() -> Arc<Self> {
        Arc::new(Progress::default())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// `Err` once cancel was requested; sprinkle at entry boundaries.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(Error::new(Code::Aborted, "cancelled"));
        }
        Ok(())
    }

    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    pub fn set_item(&self, name: &str) {
        let mut item = self.item.lock().unwrap_or_else(PoisonError::into_inner);
        item.clear();
        item.push_str(name);
    }

    pub fn item(&self) -> String {
        self.item
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn warn(&self, msg: impl Into<String>) {
        self.warnings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(msg.into());
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// `1536` → `1.5 KiB`.
pub fn human(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Seconds → `42s`, `3m05s`, `1h07m`.
pub fn hms(s: u64) -> String {
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// Counts bytes into `progress.done` and fails the read once the job is cancelled.
pub struct CountingReader<R> {
    inner: R,
    progress: Arc<Progress>,
}

impl<R> CountingReader<R> {
    pub fn new(inner: R, progress: Arc<Progress>) -> Self {
        CountingReader { inner, progress }
    }

    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.is_cancelled() {
            return Err(cancelled_error());
        }
        let n = self.inner.read(buf)?;
        self.progress.add(n as u64);
        Ok(n)
    }
}

impl<R: io::Seek> io::Seek for CountingReader<R> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_the_go_cli() {
        for c in [
            Code::MissingBinary,
            Code::UnsupportedInput,
            Code::BadRequest,
        ] {
            assert_eq!(c.exit_code(), 1, "{}", c.as_str());
        }
        for c in [
            Code::IoError,
            Code::PermissionDenied,
            Code::NotFound,
            Code::Aborted,
        ] {
            assert_eq!(c.exit_code(), 2, "{}", c.as_str());
        }
    }

    #[test]
    fn io_errors_are_classified() {
        let nf = Error::io("x", io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(nf.code, Code::NotFound);
        let pd = Error::io("x", io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(pd.code, Code::PermissionDenied);
        assert_eq!(Error::io("x", cancelled_error()).code, Code::Aborted);
        assert_eq!(Error::io("x", io::Error::other("boom")).code, Code::IoError);
    }

    #[test]
    fn counting_reader_counts_and_cancels() {
        let p = Progress::new();
        let mut r = CountingReader::new(&b"hello world"[..], p.clone());
        let mut buf = [0u8; 5];
        r.read_exact(&mut buf).unwrap();
        assert_eq!(p.snapshot().0, 5);
        p.cancel();
        let err = r.read(&mut buf).unwrap_err();
        assert!(is_aborted(&err));
        assert_ne!(err.kind(), io::ErrorKind::Interrupted);
    }
}
