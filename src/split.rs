//! Numbered split sets: `x.7z.001`, `x.7z.002`, … as written by `7z -v` or
//! `handy c --split`. The parts are one archive cut into pieces, so reading joins them
//! back into one stream and writing rolls over to a new part file at each boundary.
//! Both keep a single part file open, so sets with thousands of parts don't run out of
//! file handles.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use tempfile::TempPath;

use crate::{Error, Result};

/// Smallest accepted `--split` size; smaller parts only make piles of files.
pub const MIN_SPLIT: u64 = 64 << 10;

/// The parts of a split set, in order, read as one seekable byte stream. One part is
/// just a file.
pub struct Joined {
    paths: Vec<PathBuf>,
    /// Cumulative end offset of each part.
    ends: Vec<u64>,
    pos: u64,
    /// The open part and the offset of its file cursor within the joined stream.
    cur: Option<(usize, File)>,
}

impl Joined {
    pub fn open(paths: &[PathBuf]) -> Result<Self> {
        let mut ends = Vec::with_capacity(paths.len());
        let mut end = 0;
        for p in paths {
            end += fs::metadata(p)
                .map_err(|e| Error::io(p.display(), e))?
                .len();
            ends.push(end);
        }
        let mut j = Joined {
            paths: paths.to_vec(),
            ends,
            pos: 0,
            cur: None,
        };
        // Open the first part now so a missing file fails here with its path.
        if !j.paths.is_empty() {
            j.open_part(0)
                .map_err(|e| Error::io(paths[0].display(), e))?;
        }
        Ok(j)
    }

    pub fn len(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn start(&self, i: usize) -> u64 {
        if i == 0 { 0 } else { self.ends[i - 1] }
    }

    /// Open part `i` with its cursor at `self.pos`.
    fn open_part(&mut self, i: usize) -> io::Result<&mut File> {
        if !matches!(self.cur, Some((j, _)) if j == i) {
            let path = &self.paths[i];
            let mut f = File::open(path)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
            f.seek(SeekFrom::Start(self.pos - self.start(i)))?;
            self.cur = Some((i, f));
        }
        Ok(&mut self.cur.as_mut().expect("just opened").1)
    }
}

impl Read for Joined {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len() {
            return Ok(0);
        }
        let i = self.ends.partition_point(|&e| e <= self.pos);
        let want = buf.len().min((self.ends[i] - self.pos) as usize);
        let n = self.open_part(i)?.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{} shrank while reading", self.paths[i].display()),
            ));
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Joined {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len().checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        if new != self.pos {
            self.pos = new;
            // Stay on the open part when the target is inside it; otherwise reopen lazily.
            match self.cur.take() {
                Some((i, mut f)) if new >= self.start(i) && new < self.ends[i] => {
                    f.seek(SeekFrom::Start(new - self.start(i)))?;
                    self.cur = Some((i, f));
                }
                _ => {}
            }
        }
        Ok(new)
    }
}

/// Writes one archive as `size`-byte parts: hidden `.partial` temp files next to the
/// output, deleted on drop until [`SplitWriter::finish`] hands them over. Seeking back
/// into an earlier part (zip header fix-ups, the 7z start header) reopens it.
pub struct SplitWriter {
    size: u64,
    dir: PathBuf,
    prefix: String,
    parts: Vec<TempPath>,
    /// The open part; its file cursor is at `self.pos`.
    cur: Option<(usize, File)>,
    pos: u64,
    len: u64,
}

impl SplitWriter {
    /// Parts land in `dir`, named after `name` until they are persisted.
    pub fn new(dir: &Path, name: &str, size: u64) -> Self {
        SplitWriter {
            size,
            dir: dir.to_path_buf(),
            prefix: format!(".{name}."),
            parts: Vec::new(),
            cur: None,
            pos: 0,
            len: 0,
        }
    }

    /// Bytes written so far (the archive size).
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Sync the open part and return every part, in order.
    pub fn finish(mut self) -> io::Result<Vec<TempPath>> {
        if self.parts.is_empty() {
            self.new_part()?; // an empty archive is still one (empty) part
        }
        if let Some((_, f)) = self.cur.take() {
            f.sync_all()?;
        }
        Ok(self.parts)
    }

    fn new_part(&mut self) -> io::Result<File> {
        let mut b = tempfile::Builder::new();
        b.prefix(&self.prefix).suffix(".partial");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            b.permissions(fs::Permissions::from_mode(0o666)); // umask then applies
        }
        let (f, path) = b.tempfile_in(&self.dir)?.into_parts();
        self.parts.push(path);
        Ok(f)
    }

    /// The part holding `self.pos`, cursor positioned.
    fn part(&mut self) -> io::Result<&mut File> {
        let i = (self.pos / self.size) as usize;
        if !matches!(self.cur, Some((j, _)) if j == i) {
            if let Some((_, f)) = self.cur.take() {
                f.sync_all()?; // the writer is moving on; this part is done
            }
            let mut f = match i.cmp(&self.parts.len()) {
                std::cmp::Ordering::Less => OpenOptions::new().write(true).open(&self.parts[i])?,
                std::cmp::Ordering::Equal => self.new_part()?,
                std::cmp::Ordering::Greater => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "split writer: write past the end",
                    ));
                }
            };
            f.seek(SeekFrom::Start(self.pos % self.size))?;
            self.cur = Some((i, f));
        }
        Ok(&mut self.cur.as_mut().expect("just opened").1)
    }
}

impl Write for SplitWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let room = (self.size - self.pos % self.size) as usize;
        let n = self.part()?.write(&buf[..buf.len().min(room)])?;
        self.pos += n as u64;
        self.len = self.len.max(self.pos);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(()) // File has no buffer; finish() syncs
    }
}

impl Seek for SplitWriter {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        if new != self.pos {
            self.pos = new;
            match self.cur.take() {
                Some((i, mut f)) if new / self.size == i as u64 => {
                    f.seek(SeekFrom::Start(new % self.size))?;
                    self.cur = Some((i, f));
                }
                Some((_, f)) => f.sync_all()?,
                None => {}
            }
        }
        Ok(new)
    }
}

/// `2G`, `500M`, `64k`, `1GiB`, `4096`: 1024-based like `7z -v`. `None` if malformed.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: u64 = s[..end].parse().ok()?;
    let unit = s[end..].trim().to_ascii_lowercase();
    let unit = unit
        .strip_suffix("ib")
        .or_else(|| unit.strip_suffix('b'))
        .unwrap_or(&unit);
    let shift = match unit {
        "" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        "t" => 40,
        _ => return None,
    };
    n.checked_mul(1 << shift)
}

/// `out.7z` + 3 → `out.7z.003`.
pub fn part_name(base: &Path, i: usize) -> PathBuf {
    let mut s = base.as_os_str().to_owned();
    s.push(format!(".{i:03}"));
    s.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size("64k"), Some(64 << 10));
        assert_eq!(parse_size("2G"), Some(2 << 30));
        assert_eq!(parse_size("1GiB"), Some(1 << 30));
        assert_eq!(parse_size("500 MB"), Some(500 << 20));
        assert_eq!(parse_size("1.5G"), None);
        assert_eq!(parse_size("G"), None);
        assert_eq!(parse_size("3x"), None);
        assert_eq!(parse_size("99999999999T"), None);
    }

    #[test]
    fn write_seek_back_and_read_joined() {
        let d = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 7) as u8).collect();
        let mut w = SplitWriter::new(d.path(), "x.bin", 4096);
        w.write_all(&data).unwrap();
        // patch bytes that straddle the first boundary, as a zip/7z writer would
        w.seek(SeekFrom::Start(4094)).unwrap();
        w.write_all(b"ABCD").unwrap();
        w.seek(SeekFrom::End(0)).unwrap();
        w.write_all(b"tail").unwrap();
        assert_eq!(w.len(), 10_004);
        let parts = w.finish().unwrap();
        let sizes: Vec<u64> = parts
            .iter()
            .map(|p| fs::metadata(p).unwrap().len())
            .collect();
        assert_eq!(sizes, [4096, 4096, 1812]);

        let mut want = data.clone();
        want[4094..4098].copy_from_slice(b"ABCD");
        want.extend_from_slice(b"tail");
        let paths: Vec<PathBuf> = parts.iter().map(|p| p.to_path_buf()).collect();
        let mut j = Joined::open(&paths).unwrap();
        assert_eq!(j.len(), 10_004);
        let mut got = Vec::new();
        j.read_to_end(&mut got).unwrap();
        assert_eq!(got, want);
        // random access across parts
        let mut b = [0u8; 6];
        j.seek(SeekFrom::Start(4092)).unwrap();
        j.read_exact(&mut b).unwrap();
        assert_eq!(&b, &want[4092..4098]);
        j.seek(SeekFrom::End(-4)).unwrap();
        j.read_exact(&mut b[..4]).unwrap();
        assert_eq!(&b[..4], b"tail");
        j.seek(SeekFrom::Current(-8)).unwrap();
        j.read_exact(&mut b[..4]).unwrap();
        assert_eq!(&b[..4], &want[9996..10_000]);
        drop(parts); // temp parts are removed
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn names() {
        assert_eq!(
            part_name(Path::new("d/out.7z"), 3),
            PathBuf::from("d/out.7z.003")
        );
        assert_eq!(
            part_name(Path::new("o.zip"), 1000),
            PathBuf::from("o.zip.1000")
        );
    }
}
