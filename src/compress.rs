//! Atomic compression: everything is written to a hidden `.partial` temp file next to the
//! output (or one per part with `split`) and renamed into place only on success, so a
//! failed or cancelled run never leaves a half-written archive.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use tempfile::{NamedTempFile, TempPath};

use crate::codec::{Encoder, lzma_mt, threads};
use crate::format::{self, Format};
use crate::split::{self, SplitWriter};
use crate::{Code, CountingReader, Error, Progress, Result};

const WRITE_BUF: usize = 1 << 20;

#[derive(Debug, Clone, Default)]
pub struct CompressRequest {
    pub sources: Vec<PathBuf>,
    /// Output file. `None` = `<first source name>.<default ext>` next to the first source.
    pub output: Option<PathBuf>,
    /// Explicit format; otherwise taken from the output name, else the OS default.
    pub format: Option<Format>,
    /// 1 (fastest) – 9 (smallest); `None` = codec default.
    pub level: Option<u32>,
    /// Replace an existing output. Otherwise a free name is picked (`x-1.tar.zst`).
    pub overwrite: bool,
    /// Cut the archive into parts of this many bytes: `<output>.001`, `.002`, ...
    pub split: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub format: Format,
    /// The archive, or the first part of a split set (what `extract` takes).
    pub output: PathBuf,
    /// Every part of a split set, in order; empty otherwise.
    pub parts: Vec<PathBuf>,
    pub entries: u64,
    /// Size of the written archive (all parts together).
    pub bytes: u64,
}

pub fn compress(req: &CompressRequest, p: &Arc<Progress>) -> Result<Outcome> {
    run(req, p).map_err(|e| {
        if p.is_cancelled() {
            Error::new(Code::Aborted, "cancelled")
        } else {
            e
        }
    })
}

enum Kind {
    File(u64),
    Dir,
    Link(PathBuf),
}

struct Entry {
    abs: PathBuf,
    /// Archive name, `/`-separated.
    name: String,
    kind: Kind,
    meta: fs::Metadata,
}

fn run(req: &CompressRequest, p: &Arc<Progress>) -> Result<Outcome> {
    let first = req
        .sources
        .first()
        .ok_or_else(|| Error::new(Code::BadRequest, "nothing to compress"))?;
    let first_meta = fs::metadata(first).map_err(|e| Error::io(first.display(), e))?;
    let single_file = req.sources.len() == 1 && first_meta.is_file();

    let format = match (req.format, &req.output) {
        (Some(f), _) => f,
        (None, Some(out)) => out.to_str().and_then(format::from_ext).ok_or_else(|| {
            Error::new(
                Code::BadRequest,
                format!("can't tell the format from {:?}", out.display().to_string()),
            )
            .with_detail("use a known extension (.tar.zst, .zip, .7z, ...) or --format")
        })?,
        (None, None) => format::default_format(single_file),
    };
    match format {
        Format::Rar => {
            return Err(Error::new(
                Code::UnsupportedInput,
                "RAR archives can't be written; use zip or 7z",
            ));
        }
        Format::Stream(_) if !single_file => {
            return Err(Error::new(
                Code::BadRequest,
                format!("a {} stream holds exactly one file", format.ext()),
            )
            .with_detail(format!(
                "use .tar{} for folders or several files",
                format.ext()
            )));
        }
        _ => {}
    }
    let output = match &req.output {
        Some(o) => o.clone(),
        None => default_output(first, format),
    };
    if let Some(size) = req.split {
        if size < split::MIN_SPLIT {
            return Err(Error::new(
                Code::BadRequest,
                "split size must be at least 64K",
            ));
        }
        if format::split_part(&file_name(&output).to_ascii_lowercase()).is_some() {
            return Err(Error::new(
                Code::BadRequest,
                format!("{} already ends in a part number", output.display()),
            )
            .with_detail("name the whole set (out.7z); parts become out.7z.001, .002, ..."));
        }
    }

    let entries = gather(&req.sources, p)?;
    let total: u64 = entries
        .iter()
        .map(|e| if let Kind::File(n) = e.kind { n } else { 0 })
        .sum();
    p.total.store(total, Ordering::Relaxed);

    let dir = match output.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    fs::create_dir_all(&dir).map_err(|e| Error::io(dir.display(), e))?;
    let (tmp, out) = match req.split {
        Some(size) => (
            None,
            Out::Split(SplitWriter::new(&dir, &file_name(&output), size)),
        ),
        None => {
            let prefix = format!(".{}.", file_name(&output));
            let mut builder = tempfile::Builder::new();
            builder.prefix(&prefix).suffix(".partial");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(fs::Permissions::from_mode(0o666)); // umask then applies
            }
            let tmp = builder
                .tempfile_in(&dir)
                .map_err(|e| Error::io(dir.display(), e))?;
            let out = tmp
                .as_file()
                .try_clone()
                .map_err(|e| Error::io(tmp.path().display(), e))?;
            (Some(tmp), Out::File(out))
        }
    };
    let out = BufWriter::with_capacity(WRITE_BUF, out);

    let io_err = |e: io::Error| Error::io(output.display(), e);
    let out = match format {
        Format::Tar(codec) => {
            let enc = Encoder::new(codec, out, req.level).map_err(io_err)?;
            let enc = write_tar(enc, &entries, p)?;
            enc.finish().map_err(io_err)?
        }
        Format::Stream(codec) => {
            let mut enc = Encoder::new(codec, out, req.level).map_err(io_err)?;
            let e = &entries[0];
            copy_file(e, &mut enc, p)?;
            enc.finish().map_err(io_err)?
        }
        Format::Zip => write_zip(out, &entries, req.level, p)?,
        Format::SevenZ => write_7z(out, &entries, req.level, p)?,
        Format::Rar => unreachable!("rejected above"),
    };

    let (output, parts, bytes) = match close(out).map_err(io_err)? {
        Out::File(f) => {
            let bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
            let tmp = tmp.expect("a single-file job has its temp file");
            (persist(tmp, &output, req.overwrite)?, vec![], bytes)
        }
        Out::Split(w) => {
            let bytes = w.len();
            let parts = persist_parts(w.finish().map_err(io_err)?, &output, req.overwrite)?;
            (parts[0].clone(), parts, bytes)
        }
    };
    Ok(Outcome {
        format,
        output,
        parts,
        entries: p.entries.load(Ordering::Relaxed),
        bytes,
    })
}

/// Where the archive bytes go: one temp file, or a set of parts.
enum Out {
    File(File),
    Split(SplitWriter),
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Out::File(f) => f.write(buf),
            Out::Split(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Out::File(f) => f.flush(),
            Out::Split(w) => w.flush(),
        }
    }
}

impl Seek for Out {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Out::File(f) => f.seek(to),
            Out::Split(w) => w.seek(to),
        }
    }
}

/// Flush the buffer and make a single file durable (a split set syncs in `finish`).
fn close(mut w: BufWriter<Out>) -> io::Result<Out> {
    w.flush()?;
    let out = w.into_inner().map_err(|e| e.into_error())?;
    if let Out::File(f) = &out {
        f.sync_all()?;
    }
    Ok(out)
}

/// `<name>.<ext>` next to `src`; a source with no usable name (like `/`) becomes `archive`.
pub fn default_output(src: &Path, format: Format) -> PathBuf {
    let abs = std::path::absolute(src).unwrap_or_else(|_| src.to_path_buf());
    let name = abs
        .file_name()
        .map_or_else(|| "archive".into(), |n| n.to_string_lossy().into_owned());
    let dir = abs.parent().map_or_else(|| abs.clone(), Path::to_path_buf);
    dir.join(format!("{name}{}", format.ext()))
}

/// Rename the finished temp file into place. Without `overwrite`, take the first free
/// candidate name; `persist_noclobber` makes the "is it free?" check atomic.
fn persist(mut tmp: NamedTempFile, output: &Path, overwrite: bool) -> Result<PathBuf> {
    if overwrite {
        tmp.persist(output)
            .map_err(|e| Error::io(output.display(), e.error))?;
        return Ok(output.to_path_buf());
    }
    for candidate in format::candidates(output) {
        match tmp.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => tmp = e.file,
            Err(e) => return Err(Error::io(candidate.display(), e.error)),
        }
    }
    Err(Error::new(
        Code::IoError,
        format!("no free name next to {}", output.display()),
    ))
}

/// Rename finished parts to `<output>.001`, `.002`, ... Without `overwrite`, take the
/// first candidate base whose part names (and the next one, which would belong to an
/// older, longer set) are all free.
fn persist_parts(parts: Vec<TempPath>, output: &Path, overwrite: bool) -> Result<Vec<PathBuf>> {
    let n = parts.len();
    let names = |base: &Path| {
        (1..=n)
            .map(|i| split::part_name(base, i))
            .collect::<Vec<_>>()
    };
    if overwrite {
        let to = names(output);
        for (tmp, dest) in parts.into_iter().zip(&to) {
            tmp.persist(dest)
                .map_err(|e| Error::io(dest.display(), e.error))?;
        }
        // Leftover parts of an older, longer set would be read as part of this one.
        for i in n + 1.. {
            if fs::remove_file(split::part_name(output, i)).is_err() {
                break;
            }
        }
        return Ok(to);
    }
    let base = format::candidates(output)
        .find(|b| (1..=n + 1).all(|i| split::part_name(b, i).symlink_metadata().is_err()))
        .ok_or_else(|| {
            Error::new(
                Code::IoError,
                format!("no free name next to {}", output.display()),
            )
        })?;
    let to = names(&base);
    for (k, (tmp, dest)) in parts.into_iter().zip(&to).enumerate() {
        // ponytail: a name taken between the check above and here fails the job; retrying
        // would need the persisted parts moved back to temp names.
        if let Err(e) = tmp.persist_noclobber(dest) {
            for done in &to[..k] {
                let _ = fs::remove_file(done);
            }
            return Err(Error::io(dest.display(), e.error));
        }
    }
    Ok(to)
}

/// Collect everything to pack, sorted for reproducible archives. Top-level sources are
/// followed if they are symlinks; links inside folders are stored as links.
fn gather(sources: &[PathBuf], p: &Progress) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut special = 0u64;
    for src in sources {
        let meta = fs::metadata(src).map_err(|e| Error::io(src.display(), e))?;
        let abs = std::path::absolute(src).unwrap_or_else(|_| src.clone());
        let name = abs
            .file_name()
            .map_or_else(|| "archive".into(), |n| n.to_string_lossy().into_owned());
        if meta.is_dir() {
            out.push(Entry {
                abs: src.clone(),
                name: name.clone(),
                kind: Kind::Dir,
                meta,
            });
            walk(src, &name, &mut out, &mut special)?;
        } else if meta.is_file() {
            out.push(Entry {
                abs: src.clone(),
                name,
                kind: Kind::File(meta.len()),
                meta,
            });
        } else {
            special += 1;
        }
    }
    if special > 0 {
        p.warn(format!("skipped {special} device/FIFO/socket file(s)"));
    }
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<Entry>, special: &mut u64) -> Result<()> {
    let mut children: Vec<_> = fs::read_dir(dir)
        .and_then(|rd| rd.collect::<io::Result<Vec<_>>>())
        .map_err(|e| Error::io(dir.display(), e))?;
    children.sort_by_key(|c| c.file_name());
    for c in children {
        let abs = c.path();
        let meta = fs::symlink_metadata(&abs).map_err(|e| Error::io(abs.display(), e))?;
        let name = format!("{prefix}/{}", c.file_name().to_string_lossy());
        let ft = meta.file_type();
        let kind = if ft.is_dir() {
            Kind::Dir
        } else if ft.is_file() {
            Kind::File(meta.len())
        } else if ft.is_symlink() {
            Kind::Link(fs::read_link(&abs).map_err(|e| Error::io(abs.display(), e))?)
        } else {
            *special += 1; // FIFOs would block forever on open
            continue;
        };
        let is_dir = matches!(kind, Kind::Dir);
        out.push(Entry {
            abs: abs.clone(),
            name: name.clone(),
            kind,
            meta,
        });
        if is_dir {
            walk(&abs, &name, out, special)?;
        }
    }
    Ok(())
}

fn copy_file(e: &Entry, w: &mut dyn Write, p: &Arc<Progress>) -> Result<()> {
    p.check()?;
    p.set_item(&e.name);
    let f = File::open(&e.abs).map_err(|err| Error::io(e.abs.display(), err))?;
    io::copy(&mut CountingReader::new(f, p.clone()), w)
        .map_err(|err| Error::io(e.abs.display(), err))?;
    p.entries.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

fn write_tar<W: Write>(w: W, entries: &[Entry], p: &Arc<Progress>) -> Result<W> {
    let mut b = tar::Builder::new(w);
    let io_err = |name: &str, e| Error::io(name, e);
    for e in entries {
        p.check()?;
        let mut h = tar::Header::new_gnu();
        h.set_metadata_in_mode(&e.meta, tar::HeaderMode::Complete);
        match &e.kind {
            Kind::Dir => {
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, format!("{}/", e.name), io::empty())
                    .map_err(|err| io_err(&e.name, err))?;
            }
            Kind::Link(target) => {
                h.set_entry_type(tar::EntryType::Symlink);
                h.set_size(0);
                b.append_link(&mut h, &e.name, target)
                    .map_err(|err| io_err(&e.name, err))?;
            }
            Kind::File(len) => {
                h.set_entry_type(tar::EntryType::Regular);
                h.set_size(*len);
                p.set_item(&e.name);
                let f = File::open(&e.abs).map_err(|err| Error::io(e.abs.display(), err))?;
                // If the file grows while we pack it, tar would write a corrupt entry;
                // cap the read at the size recorded in the header.
                let r = io::Read::take(CountingReader::new(f, p.clone()), *len);
                b.append_data(&mut h, &e.name, r)
                    .map_err(|err| io_err(&e.name, err))?;
                p.entries.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    b.into_inner().map_err(|e| Error::io("tar", e))
}

/// Files at least this big stream through the zip writer on the calling thread.
const ZIP_LARGE: u64 = 64 << 20;
/// A batch of entries for one zip worker closes at this many file bytes or entries.
const ZIP_BATCH: u64 = 4 << 20;
const ZIP_BATCH_ENTRIES: usize = 256;
/// Most source bytes queued for zip workers at once (bounds the memory held).
const ZIP_INFLIGHT: u64 = 1 << 30;
/// Files at least this big are probed, and stored if their start doesn't shrink.
const PROBE: u64 = 1 << 20;

type Batch = Result<Vec<u8>>;

/// Zip in parallel: workers zip runs of consecutive entries into small in-memory zips,
/// which are merged in order, so the archive matches the walk order.
fn write_zip(
    out: BufWriter<Out>,
    entries: &[Entry],
    level: Option<u32>,
    p: &Arc<Progress>,
) -> Result<BufWriter<Out>> {
    let n = threads() as usize;
    let mut z = zip::ZipWriter::new(out);
    let (jobs, rx) = mpsc::sync_channel::<(&[Entry], mpsc::Sender<Batch>)>(n);
    let rx = Mutex::new(rx);
    thread::scope(|s| -> Result<()> {
        let jobs = jobs; // dropped on return, so the workers stop before the scope joins them
        for _ in 0..n {
            s.spawn(|| {
                loop {
                    let job = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok((batch, done)) = job else { break };
                    let _ = done.send(zip_batch(batch, level, p));
                }
            });
        }
        let large = |e: &Entry| matches!(e.kind, Kind::File(len) if len >= ZIP_LARGE);
        let mut queue: VecDeque<(mpsc::Receiver<Batch>, u64)> = VecDeque::new();
        let mut inflight = 0u64;
        let mut rest = entries;
        while let Some(first) = rest.first() {
            p.check()?;
            if large(first) {
                while let Some(b) = queue.pop_front() {
                    merge(&mut z, b)?;
                }
                inflight = 0;
                // ponytail: one big entry deflates on this thread; splitting it across
                // cores needs a streaming raw-entry API the zip crate doesn't have.
                add_entry(&mut z, first, level, p)?;
                rest = &rest[1..];
                continue;
            }
            let (mut k, mut bytes) = (0, 0);
            while k < rest.len().min(ZIP_BATCH_ENTRIES) && bytes < ZIP_BATCH && !large(&rest[k]) {
                if let Kind::File(len) = rest[k].kind {
                    bytes += len;
                }
                k += 1;
            }
            let (batch, tail) = rest.split_at(k);
            rest = tail;
            while !queue.is_empty() && (queue.len() >= 2 * n || inflight + bytes > ZIP_INFLIGHT) {
                inflight -= merge(&mut z, queue.pop_front().expect("not empty"))?;
            }
            let (done, result) = mpsc::channel();
            jobs.send((batch, done)).map_err(|_| crashed())?;
            queue.push_back((result, bytes));
            inflight += bytes;
        }
        while let Some(b) = queue.pop_front() {
            merge(&mut z, b)?;
        }
        Ok(())
    })?;
    z.finish().map_err(|err| zip_err("zip", err))
}

/// Zip a run of entries into memory (on a worker thread). One writer per batch reuses
/// one deflate state for all its files; a fresh ~300 KB state per file fragments the
/// heap until it holds hundreds of MB.
fn zip_batch(batch: &[Entry], level: Option<u32>, p: &Arc<Progress>) -> Batch {
    let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for e in batch {
        add_entry(&mut z, e, level, p)?;
    }
    Ok(z.finish().map_err(|err| zip_err("zip", err))?.into_inner())
}

/// Append the next finished batch; returns the source bytes it frees.
fn merge<W: Write + Seek>(
    z: &mut zip::ZipWriter<W>,
    (result, bytes): (mpsc::Receiver<Batch>, u64),
) -> Result<u64> {
    let data = result.recv().map_err(|_| crashed())??;
    let batch = zip::ZipArchive::new(io::Cursor::new(data)).map_err(|err| zip_err("zip", err))?;
    z.merge_archive(batch).map_err(|err| zip_err("zip", err))?;
    Ok(bytes)
}

fn add_entry<W: Write + Seek>(
    z: &mut zip::ZipWriter<W>,
    e: &Entry,
    level: Option<u32>,
    p: &Arc<Progress>,
) -> Result<()> {
    let opts = zip_options(e, level);
    match &e.kind {
        Kind::Dir => z.add_directory(format!("{}/", e.name), opts),
        Kind::Link(target) => z.add_symlink(&e.name, target.to_string_lossy(), opts),
        Kind::File(len) => {
            z.start_file(&e.name, opts.large_file(*len >= u64::from(u32::MAX)))
                .map_err(|err| zip_err(&e.name, err))?;
            return copy_file(e, z, p);
        }
    }
    .map_err(|err| zip_err(&e.name, err))
}

fn zip_options(e: &Entry, level: Option<u32>) -> zip::write::SimpleFileOptions {
    use zip::CompressionMethod::{Deflated, Stored};
    let mut opts = zip::write::SimpleFileOptions::default();
    opts = match e.kind {
        Kind::File(len) if len >= PROBE && incompressible(&e.abs) => {
            opts.compression_method(Stored)
        }
        _ => opts
            .compression_method(Deflated)
            .compression_level(level.map(i64::from)),
    };
    if let Some(t) = e.meta.modified().ok().and_then(dos_time) {
        opts = opts.last_modified_time(t);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        opts = opts.unix_permissions(e.meta.permissions().mode() & 0o777);
    }
    opts
}

/// Whether deflate barely shrinks the file's first MiB, as with photos, video, archives
/// and random data. Storing those costs nothing and saves all the CPU.
fn incompressible(path: &Path) -> bool {
    let mut head = Vec::new();
    if File::open(path)
        .and_then(|f| f.take(PROBE).read_to_end(&mut head))
        .is_err()
    {
        return false; // the real read reports the error
    }
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&head)
        .and_then(|()| enc.finish())
        .is_ok_and(|out| out.len() as u64 * 100 >= head.len() as u64 * 97)
}

fn zip_err(name: &str, e: zip::result::ZipError) -> Error {
    Error::new(Code::IoError, format!("{name}: {e}"))
}

fn crashed() -> Error {
    Error::new(Code::IoError, "a zip worker thread crashed")
}

fn write_7z(
    out: BufWriter<Out>,
    entries: &[Entry],
    level: Option<u32>,
    p: &Arc<Progress>,
) -> Result<BufWriter<Out>> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, encoder_options::Lzma2Options};
    let sz_err = |e: sevenz_rust2::Error| Error::new(Code::IoError, format!("7z: {e}"));
    let mut w = ArchiveWriter::new(out).map_err(sz_err)?;
    let lvl = level.unwrap_or(6);
    // Independent chunks let LZMA2 use the cores at a small ratio cost; lzma_mt caps
    // the threads so the encoders fit the memory budget.
    let (n, block) = lzma_mt(lvl);
    w.set_content_methods(vec![Lzma2Options::from_level_mt(lvl, n, block).into()]);
    // Solid blocks: one LZMA2 stream over many files. Pushing files one by one
    // restarts the encoder per entry, which on a tree of small files is ~100x slower.
    const MAX_BLOCK: u64 = 4 << 30;
    let mut links = 0u64;
    let mut block: Vec<ArchiveEntry> = Vec::new();
    let mut readers: Vec<sevenz_rust2::SourceReader<LazyFile>> = Vec::new();
    let mut block_size = 0u64;
    let push_block = |w: &mut ArchiveWriter<_>,
                      block: &mut Vec<ArchiveEntry>,
                      readers: &mut Vec<_>,
                      size: &mut u64|
     -> Result<()> {
        if !block.is_empty() {
            w.push_archive_entries(std::mem::take(block), std::mem::take(readers))
                .map_err(sz_err)?;
            *size = 0;
        }
        Ok(())
    };
    for e in entries {
        p.check()?;
        match &e.kind {
            Kind::Dir => {
                w.push_archive_entry::<io::Empty>(
                    ArchiveEntry::from_path(&e.abs, e.name.clone()),
                    None,
                )
                .map_err(sz_err)?;
            }
            // ponytail: 7z links are skipped; store them as S_IFLNK entries if anyone needs them.
            Kind::Link(_) => links += 1,
            Kind::File(len) => {
                if block_size + len > MAX_BLOCK {
                    push_block(&mut w, &mut block, &mut readers, &mut block_size)?;
                }
                block_size += len;
                block.push(ArchiveEntry::from_path(&e.abs, e.name.clone()));
                readers.push(
                    LazyFile {
                        path: e.abs.clone(),
                        name: e.name.clone(),
                        file: None,
                        done: false,
                        p: p.clone(),
                    }
                    .into(),
                );
            }
        }
    }
    push_block(&mut w, &mut block, &mut readers, &mut block_size)?;
    if links > 0 {
        p.warn(format!(
            "skipped {links} symbolic link(s): 7z output stores files and folders only"
        ));
    }
    w.finish().map_err(|e| Error::io("7z", e))
}

/// Opens its file on first read and closes it at EOF, so a solid block over 100k files
/// never holds 100k descriptors. Counts bytes for progress and honours cancel.
struct LazyFile {
    path: PathBuf,
    name: String,
    file: Option<File>,
    done: bool,
    p: Arc<Progress>,
}

impl io::Read for LazyFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.p.is_cancelled() {
            return Err(crate::cancelled_error());
        }
        if self.file.is_none() {
            self.p.set_item(&self.name);
            self.file = Some(File::open(&self.path)?);
        }
        let n = self.file.as_mut().map_or(Ok(0), |f| f.read(buf))?;
        if n == 0 {
            self.done = true;
            self.file = None;
            self.p.entries.fetch_add(1, Ordering::Relaxed);
        }
        self.p.add(n as u64);
        Ok(n)
    }
}

/// SystemTime → zip's DOS date/time (UTC; DOS covers 1980–2107).
fn dos_time(t: SystemTime) -> Option<zip::DateTime> {
    let secs = t.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    zip::DateTime::from_date_and_time(
        u16::try_from(year).ok()?,
        month as u8,
        day as u8,
        (rem / 3600) as u8,
        (rem % 3600 / 60) as u8,
        (rem % 60) as u8,
    )
    .ok()
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn dos_time_round_trip() {
        let t = UNIX_EPOCH + Duration::from_secs(1_709_214_330); // 2024-02-29 13:45:30
        let d = dos_time(t).unwrap();
        assert_eq!(
            (
                d.year(),
                d.month(),
                d.day(),
                d.hour(),
                d.minute(),
                d.second()
            ),
            (2024, 2, 29, 13, 45, 30)
        );
        assert!(dos_time(UNIX_EPOCH).is_none(), "1970 predates DOS time");
    }

    #[test]
    fn default_output_names() {
        let fmt = Format::Tar(crate::format::Codec::Zst);
        // absolute() so "/" gains the current drive on Windows.
        let abs = |p| std::path::absolute(p).unwrap();
        assert_eq!(
            default_output(Path::new("/data/photos"), fmt),
            abs("/data").join("photos.tar.zst")
        );
        assert_eq!(
            default_output(Path::new("/"), fmt),
            abs("/").join("archive.tar.zst")
        );
    }
}
