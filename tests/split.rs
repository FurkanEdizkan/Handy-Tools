//! Numbered split sets written by `compress` (`split`) and read back by `extract`/`list`.
mod common;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use common::*;
use handy::compress::{CompressRequest, Outcome, compress};
use handy::extract::{ExtractRequest, extract};
use handy::{Code, Progress, list};

const PART: u64 = 64 << 10;

/// big/{blob.bin (300 KB noise), notes.txt, sub/c.txt}
fn tree(dir: &Path) -> (PathBuf, Vec<u8>) {
    let root = dir.join("big");
    let blob = noise(300_000);
    write(&root, "blob.bin", &blob);
    write(&root, "notes.txt", b"notes");
    write(&root, "sub/c.txt", b"see");
    (root, blob)
}

fn pack_split(src: &Path, out: &Path, overwrite: bool) -> handy::Result<Outcome> {
    let req = CompressRequest {
        sources: vec![src.to_path_buf()],
        output: Some(out.to_path_buf()),
        overwrite,
        split: Some(PART),
        ..Default::default()
    };
    compress(&req, &Progress::new())
}

fn names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn every_format_splits_and_extracts_from_the_first_part() {
    for ext in ["7z", "zip", "tar.zst", "tar.gz", "tar.xz"] {
        let d = tempfile::tempdir().unwrap();
        let (src, blob) = tree(d.path());
        let out = pack_split(&src, &d.path().join(format!("big.{ext}")), false).unwrap();

        assert!(out.parts.len() >= 3, "{ext}: {:?}", out.parts);
        let want: Vec<String> = (1..=out.parts.len())
            .map(|i| format!("big.{ext}.{i:03}"))
            .collect();
        assert_eq!(names(&out.parts), want, "{ext}");
        assert_eq!(out.output, out.parts[0]);
        let sizes: Vec<u64> = out
            .parts
            .iter()
            .map(|p| fs::metadata(p).unwrap().len())
            .collect();
        assert!(
            sizes[..sizes.len() - 1].iter().all(|&s| s == PART),
            "{ext}: {sizes:?}"
        );
        assert_eq!(sizes.iter().sum::<u64>(), out.bytes, "{ext}");

        let l = list::list(&out.parts[0], None, None, &Progress::new()).unwrap();
        assert_eq!(l.volumes, out.parts, "{ext}");
        assert_eq!(l.total_entries, 5, "{ext}: big/, blob, notes, sub/, c");

        fs::remove_dir_all(&src).unwrap();
        let req = ExtractRequest {
            source: out.parts[0].clone(),
            ..Default::default()
        };
        let x = extract(&req, &Progress::new()).unwrap();
        assert_eq!(x.output, d.path().join("big"), "{ext}");
        assert_eq!(fs::read(src.join("blob.bin")).unwrap(), blob, "{ext}");
        assert_eq!(read(src.join("sub/c.txt")), "see", "{ext}");
        assert!(
            !ls(d.path()).iter().any(|n| n.contains("partial")),
            "{ext}: leftovers"
        );
    }
}

#[test]
fn a_single_file_stream_splits_too() {
    let d = tempfile::tempdir().unwrap();
    let data = noise(200_000);
    let src = write(d.path(), "dump.bin", &data);
    let req = CompressRequest {
        sources: vec![src.clone()],
        output: Some(d.path().join("dump.bin.zst")),
        split: Some(PART),
        ..Default::default()
    };
    let out = compress(&req, &Progress::new()).unwrap();
    assert!(out.parts.len() >= 3);
    fs::remove_file(&src).unwrap();
    let req = ExtractRequest {
        source: out.parts[1].clone(), // any part finds the whole set
        ..Default::default()
    };
    let x = extract(&req, &Progress::new()).unwrap();
    assert_eq!(x.output, src);
    assert_eq!(fs::read(&src).unwrap(), data);
}

#[test]
fn missing_part_is_reported_before_reading() {
    let d = tempfile::tempdir().unwrap();
    let (src, _) = tree(d.path());
    let out = pack_split(&src, &d.path().join("big.7z"), false).unwrap();
    fs::remove_file(&out.parts[1]).unwrap();
    let req = ExtractRequest {
        source: out.parts[0].clone(),
        ..Default::default()
    };
    let err = extract(&req, &Progress::new()).unwrap_err();
    assert_eq!(err.code, Code::BadRequest);
    assert_eq!(err.detail.as_deref(), Some("big.7z.002"));
    let l = list::list(&out.parts[0], None, None, &Progress::new()).unwrap();
    assert_eq!(l.missing, ["big.7z.002"]);
}

#[test]
fn taken_names_get_a_fresh_set_and_overwrite_drops_stale_parts() {
    let d = tempfile::tempdir().unwrap();
    let (src, _) = tree(d.path());
    let out_path = d.path().join("big.zip");
    let first = pack_split(&src, &out_path, false).unwrap();
    let second = pack_split(&src, &out_path, false).unwrap();
    assert_eq!(names(&second.parts)[0], "big-1.zip.001");

    // An older, longer set under the same name: --overwrite must not leave its tail.
    let n = first.parts.len();
    for i in n + 1..=n + 2 {
        fs::write(handy::split::part_name(&out_path, i), b"stale").unwrap();
    }
    let third = pack_split(&src, &out_path, true).unwrap();
    assert_eq!(third.parts, first.parts);
    assert!(!handy::split::part_name(&out_path, n + 1).exists());

    // Without --overwrite, a base with a stray higher part is skipped too.
    fs::write(handy::split::part_name(&out_path, n + 1), b"stale").unwrap();
    let fourth = pack_split(&src, &d.path().join("big.zip"), false).unwrap();
    assert_eq!(names(&fourth.parts)[0], "big-2.zip.001");
}

#[test]
fn bad_split_requests() {
    let d = tempfile::tempdir().unwrap();
    let (src, _) = tree(d.path());
    let small = CompressRequest {
        sources: vec![src.clone()],
        output: Some(d.path().join("x.7z")),
        split: Some(1000),
        ..Default::default()
    };
    assert_eq!(
        compress(&small, &Progress::new()).unwrap_err().code,
        Code::BadRequest
    );
    let numbered = pack_split(&src, &d.path().join("x.7z.001"), false).unwrap_err();
    assert_eq!(numbered.code, Code::BadRequest);
    assert_eq!(ls(d.path()), ["big"]);
}

#[test]
fn cancel_leaves_no_parts() {
    let d = tempfile::tempdir().unwrap();
    let (src, _) = tree(d.path());
    let p = Progress::new();
    p.cancel();
    let req = CompressRequest {
        sources: vec![src],
        output: Some(d.path().join("big.tar.zst")),
        split: Some(PART),
        ..Default::default()
    };
    assert_eq!(compress(&req, &p).unwrap_err().code, Code::Aborted);
    assert_eq!(ls(d.path()), ["big"]);
}

#[test]
fn joined_zip_parts_are_an_ordinary_zip() {
    let d = tempfile::tempdir().unwrap();
    let (src, blob) = tree(d.path());
    let out = pack_split(&src, &d.path().join("big.zip"), false).unwrap();
    let mut joined = Vec::new();
    for p in &out.parts {
        fs::File::open(p).unwrap().read_to_end(&mut joined).unwrap();
    }
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(joined)).unwrap();
    let mut got = Vec::new();
    z.by_name("big/blob.bin")
        .unwrap()
        .read_to_end(&mut got)
        .unwrap();
    assert_eq!(got, blob);
}
