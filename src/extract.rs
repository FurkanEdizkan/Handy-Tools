//! Safe extraction.
//!
//! Every entry name goes through [`local_path`], only regular files and directories are
//! written (links and special files are skipped with a warning), and the default "smart"
//! mode stages into a hidden temp dir next to the archive so a failed or cancelled run
//! leaves nothing behind.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tempfile::TempDir;

use crate::codec::{self, READ_BUF};
use crate::format::{self, Codec, Format};
use crate::split::Joined;
use crate::{Code, CountingReader, Error, Progress, Result};

/// One copy buffer per job, reused for every entry.
const COPY_BUF: usize = 1 << 20;

#[derive(Debug, Clone, Default)]
pub struct ExtractRequest {
    pub source: PathBuf,
    /// Extract straight into this directory (created if missing). `None` = smart mode:
    /// a fresh folder next to the archive, or the archive's single top-level entry.
    pub dest: Option<PathBuf>,
    pub password: Option<String>,
    /// Replace files that already exist in `dest`. Smart mode never clobbers anything.
    pub overwrite: bool,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub format: Format,
    /// What the user should look at: the new folder/file (smart) or `dest`.
    pub output: PathBuf,
    pub entries: u64,
}

pub fn extract(req: &ExtractRequest, p: &Arc<Progress>) -> Result<Outcome> {
    run(req, p).map_err(|e| {
        // Decoders and the tar/zip crates wrap our cancellation error in their own types.
        if p.is_cancelled() {
            Error::new(Code::Aborted, "cancelled")
        } else {
            e
        }
    })
}

fn run(req: &ExtractRequest, p: &Arc<Progress>) -> Result<Outcome> {
    let src = &req.source;
    let meta = fs::metadata(src).map_err(|e| Error::io(src.display(), e))?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::UnsupportedInput,
            format!("{} is not a file", src.display()),
        ));
    }
    let format = format::detect(src).ok_or_else(|| {
        Error::new(
            Code::UnsupportedInput,
            format!("{} is not a recognised archive", src.display()),
        )
        .with_detail("supported: zip, tar, tar.gz/bz2/xz/zst, .gz/.bz2/.xz/.zst, 7z, rar")
    })?;
    let (volumes, missing) = format::volumes(src, format);
    if !missing.is_empty() {
        return Err(
            Error::new(Code::BadRequest, "multi-part archive is missing volumes")
                .with_detail(missing.join(", ")),
        );
    }
    let (root, staging) = match &req.dest {
        Some(d) => {
            fs::create_dir_all(d).map_err(|e| Error::io(d.display(), e))?;
            (d.clone(), None)
        }
        None => {
            let parent = parent_dir(src);
            let tmp = tempfile::Builder::new()
                .prefix(&format!(".{}.handy-partial-", file_name(src)))
                .tempdir_in(&parent)
                .map_err(|e| Error::io(parent.display(), e))?;
            (tmp.path().to_path_buf(), Some((tmp, parent)))
        }
    };
    // Inside a fresh staging dir, a later duplicate entry replaces an earlier one (tar semantics).
    let mut w = Writer {
        root: &root,
        overwrite: req.overwrite || staging.is_some(),
        p,
        links: 0,
        special: 0,
        buf: vec![0; COPY_BUF],
        made_dir: PathBuf::new(),
    };
    let password = req.password.as_deref();

    match format {
        Format::Tar(codec) => tar_entries(open_stream(&volumes, codec, p)?, &mut w)?,
        Format::Stream(codec) => {
            let name = stream_output_name(src);
            w.file(&name, &mut open_stream(&volumes, codec, p)?, None, None)?;
        }
        Format::Zip => zip_entries(counted(&volumes, p)?, password, &mut w)?,
        Format::SevenZ => sevenz_entries(counted(&volumes, p)?, password, &mut w)?,
        Format::Rar => {
            // unrar reads every volume itself; its progress is opaque, so report none.
            let fresh = staging.is_some();
            let overwrite = req.overwrite || fresh;
            crate::external::extract(src, &root, password, overwrite, fresh, p)?;
        }
    }
    w.report();

    let output = match staging {
        Some((tmp, parent)) => finalize(tmp, &parent, src)?,
        None => root.clone(),
    };
    Ok(Outcome {
        format,
        output,
        entries: p.entries.load(Ordering::Relaxed),
    })
}

/// Validate an archive entry name and turn it into a relative path. Rejects absolute
/// names, any `..`, and (on Windows) drive letters, streams and DOS device names. Both
/// `/` and `\` separate components, whatever the host.
pub fn local_path(name: &str) -> Option<PathBuf> {
    if name.starts_with(['/', '\\']) {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            p if cfg!(windows) && (p.contains(':') || is_dos_device(p)) => return None,
            p => out.push(p),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn is_dos_device(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

/// Writes entries under `root`; counts what it skips so the caller warns once.
struct Writer<'a> {
    root: &'a Path,
    overwrite: bool,
    p: &'a Progress,
    links: u64,
    special: u64,
    buf: Vec<u8>,
    /// Last directory known to exist; archives list siblings together, so this skips
    /// most `create_dir_all` calls (each costs a failing mkdir plus a stat).
    made_dir: PathBuf,
}

impl Writer<'_> {
    fn target(&self, name: &str) -> Result<PathBuf> {
        local_path(name)
            .map(|rel| self.root.join(rel))
            .ok_or_else(|| Error::new(Code::IoError, format!("unsafe entry path: {name:?}")))
    }

    fn dir(&mut self, name: &str, mode: Option<u32>) -> Result<()> {
        let path = self.target(name)?;
        fs::create_dir_all(&path).map_err(|e| Error::io(path.display(), e))?;
        set_dir_mode(&path, mode);
        self.made_dir = path;
        Ok(())
    }

    fn file(
        &mut self,
        name: &str,
        r: &mut dyn Read,
        mode: Option<u32>,
        mtime: Option<SystemTime>,
    ) -> Result<()> {
        self.p.check()?;
        let path = self.target(name)?;
        if let Some(parent) = path.parent()
            && parent != self.made_dir
        {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent.display(), e))?;
            self.made_dir = parent.to_path_buf();
        }
        let mut opts = OpenOptions::new();
        opts.write(true);
        if self.overwrite {
            opts.create(true).truncate(true);
        } else {
            opts.create_new(true); // atomic "must not exist"
        }
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(m & 0o777);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut f = opts.open(&path).map_err(|e| Error::io(path.display(), e))?;
        self.p.set_item(name);
        // Reused buffer: a fresh 1 MiB buffer per entry made extraction CPU-bound on
        // trees of small files.
        loop {
            let n = match r.read(&mut self.buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::io(name, e)),
            };
            f.write_all(&self.buf[..n])
                .map_err(|e| Error::io(path.display(), e))?;
        }
        if let Some(t) = mtime {
            let _ = f.set_modified(t); // best effort, like tar's `m` flag
        }
        self.p.entries.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn report(&self) {
        if self.links > 0 {
            self.p.warn(format!(
                "skipped {} symbolic/hard link(s): handy only extracts files and folders",
                self.links
            ));
        }
        if self.special > 0 {
            self.p
                .warn(format!("skipped {} device/FIFO entr(ies)", self.special));
        }
    }
}

/// Directories stay owner-writable so their contents (and staging cleanup) still work
/// when the archive records a read-only mode like 0555.
fn set_dir_mode(path: &Path, mode: Option<u32>) {
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode((m & 0o777) | 0o700));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// The archive's volumes (one file, or every part of a split set) as one counted stream.
/// Sets the progress total to their combined size.
pub(crate) fn counted(volumes: &[PathBuf], p: &Arc<Progress>) -> Result<CountingReader<Joined>> {
    let j = Joined::open(volumes)?;
    p.total.store(j.len(), Ordering::Relaxed);
    Ok(CountingReader::new(j, p.clone()))
}

/// Decoded stream of a tarball or bare stream, counting compressed bytes for progress.
pub(crate) fn open_stream(
    volumes: &[PathBuf],
    codec: Codec,
    p: &Arc<Progress>,
) -> Result<Box<dyn Read>> {
    if codec == Codec::Xz
        && let Some(r) = xz_parallel(volumes, p)?
    {
        return Ok(r);
    }
    let r = counted(volumes, p)?;
    let r: Box<dyn Read> = match codec {
        Codec::None => Box::new(io::BufReader::with_capacity(READ_BUF, r)),
        c => codec::decoder(c, r).map_err(|e| Error::io(volumes[0].display(), e))?,
    };
    Ok(r)
}

/// Multi-threaded xz decoding, only for files with several blocks: the parallel reader
/// holds whole blocks in memory, so a single-block file would be read entirely into RAM.
fn xz_parallel(volumes: &[PathBuf], p: &Arc<Progress>) -> Result<Option<Box<dyn Read>>> {
    // Each worker holds a whole block (24 MiB for `xz -T0` output) plus its output, so
    // cap the workers: 8 already decodes faster than disks write, at ~1/4 the memory.
    let threads = crate::codec::threads().min(8);
    if threads < 2 {
        return Ok(None);
    }
    let r = lzma_rust2::XzReaderMt::new(counted(volumes, p)?, true, threads);
    p.done.store(0, Ordering::Relaxed); // the index read at the end isn't progress
    match r {
        Ok(r) if r.block_count() > 1 => Ok(Some(Box::new(r))),
        _ => Ok(None), // the streaming reader reports any corruption with context
    }
}

fn tar_entries(r: impl Read, w: &mut Writer) -> Result<()> {
    let mut ar = tar::Archive::new(r);
    for entry in ar.entries().map_err(|e| Error::io("tar", e))? {
        let mut e = entry.map_err(|e| Error::io("tar", e))?;
        let name = String::from_utf8_lossy(&e.path_bytes()).into_owned();
        let h = e.header();
        let mode = h.mode().ok();
        let mtime = h.mtime().ok().map(|s| UNIX_EPOCH + Duration::from_secs(s));
        let t = h.entry_type();
        if t.is_dir() {
            w.dir(&name, mode)?;
        } else if t.is_file() || t == tar::EntryType::Continuous || t.is_gnu_sparse() {
            w.file(&name, &mut e, mode, mtime)?;
        } else if t.is_symlink() || t.is_hard_link() {
            w.links += 1;
        } else if t.is_pax_global_extensions() {
            // metadata only
        } else {
            w.special += 1;
        }
    }
    Ok(())
}

fn zip_entries(r: CountingReader<Joined>, password: Option<&str>, w: &mut Writer) -> Result<()> {
    let mut ar = zip::ZipArchive::new(r).map_err(zip_err)?;
    for i in 0..ar.len() {
        w.p.check()?;
        let mut f = match password {
            Some(pw) => ar.by_index_decrypt(i, pw.as_bytes()),
            None => ar.by_index(i),
        }
        .map_err(zip_err)?;
        let name = f.name().map_err(zip_err)?.into_owned();
        let mode = f.unix_mode();
        if f.is_symlink() {
            w.links += 1;
        } else if f.is_dir() {
            w.dir(&name, mode)?;
        } else {
            let mtime = f.last_modified().and_then(dos_time);
            w.file(&name, &mut f, mode, mtime)?;
        }
    }
    Ok(())
}

pub(crate) fn zip_err(e: zip::result::ZipError) -> Error {
    use zip::result::ZipError;
    match e {
        ZipError::UnsupportedArchive(m) if m == ZipError::PASSWORD_REQUIRED => {
            Error::new(Code::BadRequest, "archive is encrypted: pass --password")
        }
        ZipError::InvalidPassword => Error::new(Code::BadRequest, "wrong password"),
        ZipError::Io(e) => Error::io("zip", e),
        other => Error::new(Code::IoError, format!("zip: {other}")),
    }
}

/// DOS date/time → SystemTime.
// ponytail: DOS times carry no zone and are read as UTC (unzip uses local time). Parse the
// extended-timestamp extra field if exact zip mtimes ever matter.
fn dos_time(d: zip::DateTime) -> Option<SystemTime> {
    let (y, m) = (i64::from(d.year()), i64::from(d.month()));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + i64::from(d.day()) - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = days * 86_400
        + i64::from(d.hour()) * 3600
        + i64::from(d.minute()) * 60
        + i64::from(d.second());
    u64::try_from(secs)
        .ok()
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

fn sevenz_entries(r: CountingReader<Joined>, password: Option<&str>, w: &mut Writer) -> Result<()> {
    let pw = password.map_or_else(sevenz_rust2::Password::empty, Into::into);
    let mut ar = sevenz_rust2::ArchiveReader::new(r, pw).map_err(sevenz_err)?;
    // ponytail: each LZMA2 worker holds ~3 decoded chunks (64 MiB each in our own 7z
    // output). Measured on a 1.5 GB tree: 8 threads 1.75 s / 1.9 GB RSS, 4 threads
    // 2.1 s / 1.0 GB, 1 thread 5.7 s / 37 MB. 4 is the knee; make it memory-aware if
    // small machines need less.
    ar.set_thread_count(crate::codec::threads().min(4));
    let mut failure = None;
    let walked = ar.for_each_entries(|e, data| {
        let mode = (e.has_windows_attributes && e.windows_attributes & 0x8000 != 0)
            .then_some(e.windows_attributes >> 16);
        let res = if e.is_anti_item() {
            Ok(())
        } else if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            w.links += 1;
            Ok(())
        } else if e.is_directory() {
            w.dir(e.name(), mode)
        } else {
            let mtime = e
                .has_last_modified_date
                .then(|| e.last_modified_date().into());
            w.file(e.name(), data, mode, mtime)
        };
        res.map(|()| true).map_err(|err| {
            failure = Some(err);
            sevenz_rust2::Error::Other("stopped".into())
        })
    });
    if let Some(err) = failure {
        return Err(err);
    }
    walked.map_err(sevenz_err)
}

pub(crate) fn sevenz_err(e: sevenz_rust2::Error) -> Error {
    use sevenz_rust2::Error as E;
    match e {
        E::PasswordRequired => {
            Error::new(Code::BadRequest, "archive is encrypted: pass --password")
        }
        E::MaybeBadPassword(_) => Error::new(Code::BadRequest, "wrong password"),
        E::Io(e, ctx) => Error::io(format!("7z {ctx}"), e),
        E::FileOpen(e, path) => Error::io(path, e),
        other => Error::new(Code::IoError, format!("7z: {other}")),
    }
}

/// `notes.txt.gz` (or a part, `notes.txt.gz.001`) → `notes.txt`; a sniffed stream with
/// no known suffix gets `.out` so it can't collide with its own source.
pub(crate) fn stream_output_name(src: &Path) -> String {
    let mut name = file_name(src);
    if let Some(stem) = format::split_part(&name.to_ascii_lowercase()) {
        name.truncate(stem);
    }
    let lower = name.to_ascii_lowercase();
    for ext in [".gz", ".bz2", ".xz", ".zst"] {
        if lower.len() > ext.len() && lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    format!("{name}.out")
}

/// Move a smart extraction out of staging: a single top-level entry is lifted into
/// `parent`, otherwise staging itself becomes `parent/<stem>`. Names never clobber.
// ponytail: unique_path-then-rename can race a concurrent creator of the same name;
// renameat2(RENAME_NOREPLACE) would close that window on Linux.
fn finalize(tmp: TempDir, parent: &Path, src: &Path) -> Result<PathBuf> {
    let names: Vec<_> = fs::read_dir(tmp.path())
        .map_err(|e| Error::io(tmp.path().display(), e))?
        .filter_map(|e| e.ok().map(|e| e.file_name()))
        .collect();
    let io = |p: &Path, e| Error::io(p.display(), e);
    if let [name] = names.as_slice() {
        let to = format::unique_path(&parent.join(name)).map_err(|e| io(parent, e))?;
        fs::rename(tmp.path().join(name), &to).map_err(|e| io(&to, e))?;
        return Ok(to); // `tmp` drops and removes the now-empty staging dir
    }
    let base = file_name(src);
    let (stem, _) = format::split_ext(&base);
    let to = format::unique_path(&parent.join(stem)).map_err(|e| io(parent, e))?;
    let staging = tmp.keep();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&staging, fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = fs::rename(&staging, &to) {
        let _ = fs::remove_dir_all(&staging);
        return Err(io(&to, e));
    }
    Ok(to)
}

fn parent_dir(p: &Path) -> PathBuf {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_path_rejects_escapes() {
        for bad in [
            "../x",
            "a/../../x",
            "/etc/passwd",
            "\\x",
            "a\\..\\..\\x",
            "..",
            "",
            "./",
            "a/..",
        ] {
            assert_eq!(local_path(bad), None, "{bad:?}");
        }
        assert_eq!(
            local_path("a/b.txt"),
            Some(PathBuf::from("a").join("b.txt"))
        );
        assert_eq!(local_path("./a//b"), Some(PathBuf::from("a").join("b")));
        assert_eq!(local_path("..foo"), Some(PathBuf::from("..foo")));
        assert_eq!(local_path("a\\b"), Some(PathBuf::from("a").join("b")));
        if cfg!(windows) {
            assert_eq!(local_path("C:\\x"), None);
            assert_eq!(local_path("a/nul.txt"), None);
            assert_eq!(local_path("file.txt:stream"), None);
        }
    }

    #[test]
    fn dos_time_converts() {
        let d = zip::DateTime::from_date_and_time(2024, 2, 29, 13, 45, 30).unwrap();
        let secs = dos_time(d)
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(secs, 1_709_214_330);
    }

    #[test]
    fn stream_names() {
        assert_eq!(stream_output_name(Path::new("d/notes.txt.gz")), "notes.txt");
        assert_eq!(stream_output_name(Path::new("LOG.ZST")), "LOG");
        assert_eq!(stream_output_name(Path::new("download")), "download.out");
    }
}
