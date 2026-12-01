//! Archive format detection, output naming, and multi-volume discovery.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::codec;

/// Compression layer of a tarball or bare stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    None,
    Gz,
    Bz2,
    Xz,
    Zst,
}

impl Codec {
    fn ext(self) -> &'static str {
        match self {
            Codec::None => "",
            Codec::Gz => "gz",
            Codec::Bz2 => "bz2",
            Codec::Xz => "xz",
            Codec::Zst => "zst",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    /// `Tar(Codec::None)` is a plain `.tar`.
    Tar(Codec),
    SevenZ,
    Rar,
    /// A single compressed file with no tar inside (`notes.txt.gz`). Never `Codec::None`.
    Stream(Codec),
}

impl Format {
    /// Canonical name, also the file extension without the leading dot.
    pub fn name(self) -> String {
        match self {
            Format::Zip => "zip".into(),
            Format::Tar(Codec::None) => "tar".into(),
            Format::Tar(c) => format!("tar.{}", c.ext()),
            Format::SevenZ => "7z".into(),
            Format::Rar => "rar".into(),
            Format::Stream(c) => c.ext().into(),
        }
    }

    pub fn ext(self) -> String {
        format!(".{}", self.name())
    }

    /// Parse a user-supplied format name (`tar.zst`, `tgz`, `7z`, `zip`, ...).
    pub fn parse(name: &str) -> Option<Format> {
        from_ext(&format!("x.{}", name.trim_start_matches('.')))
    }
}

/// Format implied by a file name alone; never touches the disk. Used for `-o` names.
pub fn from_ext(name: &str) -> Option<Format> {
    let lower = name.to_ascii_lowercase();
    // A numbered part (`x.zip.001`) has the format of the archive it was cut from.
    if let Some(stem) = split_part(&lower)
        && let Some(f) = from_ext(&lower[..stem]).filter(|f| *f != Format::Rar)
    {
        return Some(f);
    }
    let ends = |s: &str| lower.ends_with(s);
    Some(if ends(".zip") {
        Format::Zip
    } else if ends(".tar") {
        Format::Tar(Codec::None)
    } else if ends(".tar.gz") || ends(".tgz") {
        Format::Tar(Codec::Gz)
    } else if ends(".tar.bz2") || ends(".tbz2") || ends(".tbz") {
        Format::Tar(Codec::Bz2)
    } else if ends(".tar.zst") || ends(".tzst") {
        Format::Tar(Codec::Zst)
    } else if ends(".tar.xz") || ends(".txz") {
        Format::Tar(Codec::Xz)
    } else if ends(".rar") || numbered_suffix(&lower, ".r").is_some() {
        Format::Rar
    } else if ends(".7z") {
        Format::SevenZ
    } else if ends(".gz") {
        Format::Stream(Codec::Gz)
    } else if ends(".bz2") {
        Format::Stream(Codec::Bz2)
    } else if ends(".xz") {
        Format::Stream(Codec::Xz)
    } else if ends(".zst") {
        Format::Stream(Codec::Zst)
    } else {
        return None;
    })
}

/// Detect the format of an existing file: extension first, then magic bytes. A bare
/// compressed stream is peeked to tell `data.gz` holding a tarball from `notes.txt.gz`.
/// `None` means "not an archive we know".
pub fn detect(path: &Path) -> Option<Format> {
    match path.to_str().and_then(from_ext) {
        Some(Format::Stream(c)) => Some(resolve_stream(path, c)),
        Some(f) => Some(f),
        None => sniff(path),
    }
}

fn sniff(path: &Path) -> Option<Format> {
    let mut head = [0u8; 8];
    let n = read_up_to(&mut File::open(path).ok()?, &mut head).ok()?;
    let head = &head[..n];
    let codec = if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Some(Format::Zip);
    } else if head.starts_with(b"Rar!") {
        return Some(Format::Rar);
    } else if head.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
        return Some(Format::SevenZ);
    } else if head.starts_with(&[0x1f, 0x8b]) {
        Codec::Gz
    } else if head.starts_with(b"BZh") {
        Codec::Bz2
    } else if head.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        Codec::Xz
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Codec::Zst
    } else {
        let tar = File::open(path).is_ok_and(|mut f| has_tar_header(&mut f));
        return tar.then_some(Format::Tar(Codec::None));
    };
    Some(resolve_stream(path, codec))
}

fn resolve_stream(path: &Path, codec: Codec) -> Format {
    let tar = File::open(path)
        .and_then(|f| codec::decoder(codec, f))
        .is_ok_and(|mut r| has_tar_header(&mut r));
    if tar {
        Format::Tar(codec)
    } else {
        Format::Stream(codec)
    }
}

/// POSIX/GNU tar header: "ustar" at offset 257. Pre-POSIX v7 tars have no magic and
/// only matter when they also lack a `.tar` extension.
fn has_tar_header(r: &mut dyn Read) -> bool {
    let mut block = [0u8; 512];
    matches!(read_up_to(r, &mut block), Ok(512)) && &block[257..262] == b"ustar"
}

fn read_up_to(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Default output format when the user gives no name: what each OS opens natively and
/// fast. A single file becomes a bare stream (`x.log.zst`), anything else a tarball.
pub fn default_format(single_file: bool) -> Format {
    match (std::env::consts::OS, single_file) {
        ("windows", _) => Format::Zip,
        ("macos", true) => Format::Stream(Codec::Gz),
        ("macos", false) => Format::Tar(Codec::Gz),
        (_, true) => Format::Stream(Codec::Zst),
        (_, false) => Format::Tar(Codec::Zst),
    }
}

/// Extensions treated as one suffix when naming outputs, so `a.tar.gz` becomes
/// `a-1.tar.gz` rather than `a.tar-1.gz`.
const COMPOUND_EXTS: [&str; 4] = [".tar.gz", ".tar.bz2", ".tar.zst", ".tar.xz"];
const MAX_UNIQUE: usize = 9999;

/// Split `dir/name.tar.gz` into (`dir/name`, `.tar.gz`).
pub fn split_ext(path: &str) -> (&str, &str) {
    let lower = path.to_ascii_lowercase();
    if let Some(head) = split_part(&lower) {
        // `x.7z.001` → (`x`, `.7z.001`)
        let stem = split_ext(&path[..head]).0.len();
        return path.split_at(stem);
    }
    if let Some(c) = COMPOUND_EXTS.iter().find(|c| lower.ends_with(*c)) {
        return path.split_at(path.len() - c.len());
    }
    let base_start = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match path[base_start..].rfind('.') {
        Some(i) if i > 0 => path.split_at(base_start + i),
        _ => (path, ""),
    }
}

/// `path`, then `stem-1.ext`, `stem-2.ext`, ... (bounded).
pub fn candidates(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let s = path.to_string_lossy().into_owned();
    (0..=MAX_UNIQUE).map(move |i| {
        if i == 0 {
            return PathBuf::from(&s);
        }
        let (stem, ext) = split_ext(&s);
        PathBuf::from(format!("{stem}-{i}{ext}"))
    })
}

/// First candidate that doesn't exist yet. Stat-only: callers finalize with a rename.
pub fn unique_path(path: &Path) -> io::Result<PathBuf> {
    for c in candidates(path) {
        match fs::symlink_metadata(&c) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(c),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "no free name: {} and -1..-{MAX_UNIQUE} all exist",
            path.display()
        ),
    ))
}

/// Volumes of a multi-part RAR (`x.part1.rar`, legacy `x.rar` + `x.r00`) or split 7z
/// (`x.7z.001`), in order, plus the names of gaps. Single-part archives yield `[path]`.
pub fn volumes(path: &Path, format: Format) -> (Vec<PathBuf>, Vec<String>) {
    // A bare relative name (`x.7z.001`) has the empty path as its parent.
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let base = path
        .file_name()
        .map(|b| b.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = base.to_ascii_lowercase();
    let names: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    let single = (vec![path.to_path_buf()], vec![]);

    // (stem, separator, suffix, first index, zero-pad width of gap names)
    let scheme = match format {
        Format::Rar => {
            if let Some((stem_l, _)) = lower
                .strip_suffix(".rar")
                .and_then(|s| s.rsplit_once(".part"))
                .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                Some((base[..stem_l.len()].to_string(), ".part", ".rar", 1, 0))
            } else if let Some(stem) = lower.strip_suffix(".rar") {
                // Legacy: x.rar + x.r00, x.r01, ... (no gap detection, as in Go).
                let stem = &base[..stem.len()];
                let mut extras: Vec<&String> = names
                    .iter()
                    .filter(|n| {
                        // the remainder must be exactly ".rNN" ("older.r00" is not "old"'s)
                        n.strip_prefix(stem)
                            .and_then(|r| numbered_suffix(&r.to_ascii_lowercase(), ".r"))
                            .is_some_and(|(head, _)| head == 0)
                    })
                    .collect();
                if extras.is_empty() {
                    return single;
                }
                extras.sort();
                let mut parts = vec![path.to_path_buf()];
                parts.extend(extras.into_iter().map(|n| dir.join(n)));
                return (parts, vec![]);
            } else {
                None
            }
        }
        _ => split_part(&lower).map(|stem| (base[..stem].to_string(), ".", "", 1, 3)),
    };
    let Some((stem, sep, suffix, first, width)) = scheme else {
        return single;
    };

    let mut found: Vec<(u32, &String)> = names
        .iter()
        .filter_map(|n| {
            let rest = n.strip_prefix(&stem)?;
            let rest_l = rest.to_ascii_lowercase();
            let num = rest_l.strip_prefix(sep)?.strip_suffix(suffix)?;
            Some((digits(num)?, n))
        })
        .collect();
    found.sort();
    if found.is_empty() {
        return single; // unreadable directory: let opening the file report it
    }
    let mut missing = vec![];
    let mut want = first;
    for (i, _) in &found {
        while want < *i {
            missing.push(format!("{stem}{sep}{want:0width$}{suffix}"));
            want += 1;
        }
        want = i + 1;
    }
    (
        found.into_iter().map(|(_, n)| dir.join(n)).collect(),
        missing,
    )
}

/// If `lower` is a numbered part of a split set (`x.7z.001`, `backup.001`), the length of
/// the name it was cut from. Three digits is the 7-Zip/HJSplit pattern; longer numbers
/// count only after a known archive extension, so `report.2024` isn't a part.
pub(crate) fn split_part(lower: &str) -> Option<usize> {
    let (stem, _) = numbered_suffix(lower, ".")?;
    let digits = lower.len() - stem - 1;
    (digits == 3 || (digits > 3 && from_ext(&lower[..stem]).is_some())).then_some(stem)
}

/// If `lower` ends with `sep` + digits, return (index where `sep` starts, number).
fn numbered_suffix(lower: &str, sep: &str) -> Option<(usize, u32)> {
    let start = lower.len() - lower.bytes().rev().take_while(u8::is_ascii_digit).count();
    let head = lower[..start].strip_suffix(sep)?;
    Some((head.len(), digits(&lower[start..])?))
}

/// Non-empty all-ASCII-digit string as a number (`parse` alone would accept "+1").
fn digits(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tar_block() -> Vec<u8> {
        let mut b = vec![0u8; 1024];
        b[257..262].copy_from_slice(b"ustar");
        b
    }

    fn compress(codec: Codec, data: &[u8]) -> Vec<u8> {
        match codec {
            Codec::None => data.to_vec(),
            Codec::Gz => {
                let mut e = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            }
            Codec::Bz2 => {
                let mut e = bzip2::write::BzEncoder::new(vec![], bzip2::Compression::fast());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            }
            Codec::Xz => {
                let mut e =
                    lzma_rust2::XzWriter::new(vec![], lzma_rust2::XzOptions::with_preset(1))
                        .unwrap();
                e.write_all(data).unwrap();
                e.finish().unwrap()
            }
            Codec::Zst => zstd::encode_all(data, 1).unwrap(),
        }
    }

    fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn extension_table() {
        let cases = [
            ("a.zip", Format::Zip),
            ("a.TAR", Format::Tar(Codec::None)),
            ("a.tar.gz", Format::Tar(Codec::Gz)),
            ("a.tgz", Format::Tar(Codec::Gz)),
            ("a.tbz2", Format::Tar(Codec::Bz2)),
            ("a.tar.zst", Format::Tar(Codec::Zst)),
            ("a.txz", Format::Tar(Codec::Xz)),
            ("a.part2.rar", Format::Rar),
            ("a.r01", Format::Rar),
            ("a.7z", Format::SevenZ),
            ("a.7z.002", Format::SevenZ),
            ("a.zip.001", Format::Zip),
            ("a.tar.zst.003", Format::Tar(Codec::Zst)),
            ("a.log.gz.001", Format::Stream(Codec::Gz)),
            ("a.7z.1000", Format::SevenZ),
            ("a.log.gz", Format::Stream(Codec::Gz)),
            ("a.zst", Format::Stream(Codec::Zst)),
        ];
        for (name, want) in cases {
            assert_eq!(from_ext(name), Some(want), "{name}");
        }
        assert_eq!(from_ext("photo.png"), None);
        assert_eq!(from_ext("report.2024"), None);
        assert_eq!(from_ext("backup.001"), None); // no inner extension: sniffed instead
        assert_eq!(Format::parse("tar.zst"), Some(Format::Tar(Codec::Zst)));
        assert_eq!(Format::parse(".7z"), Some(Format::SevenZ));
        assert_eq!(Format::Tar(Codec::Xz).ext(), ".tar.xz");
    }

    #[test]
    fn bare_stream_vs_tarball_inside() {
        let d = tempfile::tempdir().unwrap();
        for (codec, ext) in [
            (Codec::Gz, "gz"),
            (Codec::Bz2, "bz2"),
            (Codec::Xz, "xz"),
            (Codec::Zst, "zst"),
        ] {
            let tar = write(
                d.path(),
                &format!("data.{ext}"),
                &compress(codec, &tar_block()),
            );
            assert_eq!(
                detect(&tar),
                Some(Format::Tar(codec)),
                "{ext} holding a tar"
            );
            let plain = write(
                d.path(),
                &format!("notes.{ext}"),
                &compress(codec, b"hello"),
            );
            assert_eq!(detect(&plain), Some(Format::Stream(codec)), "{ext} bare");
        }
    }

    #[test]
    fn sniffs_without_extension() {
        let d = tempfile::tempdir().unwrap();
        let tgz = write(d.path(), "download", &compress(Codec::Gz, &tar_block()));
        assert_eq!(detect(&tgz), Some(Format::Tar(Codec::Gz)));
        let tar = write(d.path(), "raw", &tar_block());
        assert_eq!(detect(&tar), Some(Format::Tar(Codec::None)));
        let zip = write(d.path(), "z", b"PK\x03\x04rest");
        assert_eq!(detect(&zip), Some(Format::Zip));
        let sz = write(d.path(), "s", &[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0, 4]);
        assert_eq!(detect(&sz), Some(Format::SevenZ));
        let txt = write(d.path(), "readme", b"just text");
        assert_eq!(detect(&txt), None);
        assert_eq!(detect(&d.path().join("missing")), None);
    }

    #[test]
    fn split_ext_and_candidates() {
        assert_eq!(split_ext("dir/a.tar.gz"), ("dir/a", ".tar.gz"));
        assert_eq!(split_ext("a.png"), ("a", ".png"));
        assert_eq!(split_ext("noext"), ("noext", ""));
        assert_eq!(split_ext(".hidden"), (".hidden", ""));
        assert_eq!(split_ext("v1.2/readme"), ("v1.2/readme", ""));
        assert_eq!(split_ext("d/a.7z.001"), ("d/a", ".7z.001"));
        assert_eq!(split_ext("a.tar.zst.002"), ("a", ".tar.zst.002"));
        assert_eq!(split_ext("backup.001"), ("backup", ".001"));
        assert_eq!(split_ext("report.2024"), ("report", ".2024"));
        let c: Vec<_> = candidates(Path::new("x/a.tar.zst")).take(3).collect();
        assert_eq!(
            c,
            [
                PathBuf::from("x/a.tar.zst"),
                PathBuf::from("x/a-1.tar.zst"),
                PathBuf::from("x/a-2.tar.zst")
            ]
        );
    }

    #[test]
    fn unique_path_skips_existing() {
        let d = tempfile::tempdir().unwrap();
        let want = d.path().join("a.tar.gz");
        assert_eq!(unique_path(&want).unwrap(), want);
        fs::write(&want, b"").unwrap();
        fs::write(d.path().join("a-1.tar.gz"), b"").unwrap();
        assert_eq!(unique_path(&want).unwrap(), d.path().join("a-2.tar.gz"));
    }

    #[test]
    fn rar_part_volumes_and_gaps() {
        let d = tempfile::tempdir().unwrap();
        for n in [
            "set.part1.rar",
            "set.part2.rar",
            "set.part4.rar",
            "other.part3.rar",
        ] {
            write(d.path(), n, b"");
        }
        let (parts, missing) = volumes(&d.path().join("set.part1.rar"), Format::Rar);
        let names: Vec<_> = parts
            .iter()
            .map(|p| p.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["set.part1.rar", "set.part2.rar", "set.part4.rar"]);
        assert_eq!(missing, ["set.part3.rar"]);
    }

    #[test]
    fn rar_legacy_volumes() {
        let d = tempfile::tempdir().unwrap();
        for n in ["old.rar", "old.r01", "old.r00", "older.r00"] {
            write(d.path(), n, b"");
        }
        let (parts, missing) = volumes(&d.path().join("old.rar"), Format::Rar);
        let names: Vec<_> = parts
            .iter()
            .map(|p| p.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["old.rar", "old.r00", "old.r01"]);
        assert!(missing.is_empty());
        let (single, _) = volumes(&d.path().join("solo.rar"), Format::Rar);
        assert_eq!(single, [d.path().join("solo.rar")]);
    }

    #[test]
    fn seven_z_volumes_and_gaps() {
        let d = tempfile::tempdir().unwrap();
        for n in ["b.7z.001", "b.7z.003"] {
            write(d.path(), n, b"");
        }
        let (parts, missing) = volumes(&d.path().join("b.7z.001"), Format::SevenZ);
        assert_eq!(parts.len(), 2);
        assert_eq!(missing, ["b.7z.002"]);
    }

    #[test]
    fn numbered_volumes_for_any_format() {
        let d = tempfile::tempdir().unwrap();
        for n in [
            "t.tar.zst.002",
            "t.tar.zst.001",
            "t.tar.zst",
            "raw.001",
            "raw.002",
        ] {
            write(d.path(), n, b"");
        }
        let (parts, missing) = volumes(&d.path().join("t.tar.zst.002"), Format::Tar(Codec::Zst));
        let names: Vec<_> = parts
            .iter()
            .map(|p| p.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["t.tar.zst.001", "t.tar.zst.002"]);
        assert!(missing.is_empty());
        let (parts, _) = volumes(&d.path().join("raw.001"), Format::Zip);
        assert_eq!(parts.len(), 2);
        // a plain archive is one volume even when numbered siblings exist
        let (parts, _) = volumes(&d.path().join("t.tar.zst"), Format::Tar(Codec::Zst));
        assert_eq!(parts, [d.path().join("t.tar.zst")]);
    }
}
