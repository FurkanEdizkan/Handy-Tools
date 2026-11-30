mod common;

use std::fs;
use std::path::Path;

use common::*;
use handy::extract::{ExtractRequest, Outcome, extract};
use handy::format::{Codec, Format};
use handy::{Code, Progress};

fn smart(src: &Path) -> handy::Result<Outcome> {
    let req = ExtractRequest {
        source: src.to_path_buf(),
        ..Default::default()
    };
    extract(&req, &Progress::new())
}

#[test]
fn multi_entry_gets_stem_folder_then_unique() {
    let d = tempfile::tempdir().unwrap();
    let tar = tar_bytes(&[("a.txt", b"A"), ("b.txt", b"B")]);
    let src = write(d.path(), "bundle.tar.gz", &wrap(Codec::Gz, &tar));
    let first = smart(&src).unwrap();
    let second = smart(&src).unwrap();
    assert_eq!(first.output, d.path().join("bundle"));
    assert_eq!(second.output, d.path().join("bundle-1"));
    assert_eq!(first.format, Format::Tar(Codec::Gz));
    assert_eq!(first.entries, 2);
    assert_eq!(ls(d.path()), ["bundle", "bundle-1", "bundle.tar.gz"]);
    assert_eq!(read(d.path().join("bundle-1/b.txt")), "B");
}

#[test]
fn single_top_level_dir_is_not_nested() {
    let d = tempfile::tempdir().unwrap();
    let z = zip_bytes(
        &[
            ("proj/readme.md", b"hi"),
            ("proj/src/main.rs", b"fn main() {}"),
        ],
        None,
    );
    let src = write(d.path(), "in.zip", &z);
    assert_eq!(smart(&src).unwrap().output, d.path().join("proj"));
    assert_eq!(ls(d.path()), ["in.zip", "proj"]);
    assert_eq!(read(d.path().join("proj/src/main.rs")), "fn main() {}");
}

#[test]
fn every_tar_codec_round_trips() {
    let tar = tar_bytes(&[("dir/", b""), ("dir/x.txt", b"x"), ("y.txt", b"y")]);
    for (codec, ext) in [
        (Codec::None, "tar"),
        (Codec::Gz, "tgz"),
        (Codec::Bz2, "tar.bz2"),
        (Codec::Xz, "tar.xz"),
        (Codec::Zst, "tar.zst"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), &format!("t.{ext}"), &wrap(codec, &tar));
        let out = smart(&src).unwrap().output;
        assert_eq!(read(out.join("dir/x.txt")), "x", "{ext}");
        assert_eq!(read(out.join("y.txt")), "y", "{ext}");
    }
}

#[test]
fn bare_streams_become_one_file() {
    for (codec, ext) in [
        (Codec::Gz, "gz"),
        (Codec::Bz2, "bz2"),
        (Codec::Xz, "xz"),
        (Codec::Zst, "zst"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let src = write(
            d.path(),
            &format!("notes.txt.{ext}"),
            &wrap(codec, b"plain text"),
        );
        let out = smart(&src).unwrap();
        assert_eq!(out.format, Format::Stream(codec));
        assert_eq!(out.output, d.path().join("notes.txt"));
        assert_eq!(read(&out.output), "plain text");
    }
}

#[test]
fn sniffs_tar_gz_without_extension() {
    let d = tempfile::tempdir().unwrap();
    let tar = tar_bytes(&[("x.txt", b"X"), ("y.txt", b"Y")]);
    let src = write(d.path(), "download", &wrap(Codec::Gz, &tar));
    // "download" is the archive itself, so the folder becomes download-1.
    assert_eq!(smart(&src).unwrap().output, d.path().join("download-1"));
    assert_eq!(read(d.path().join("download-1/x.txt")), "X");
}

#[test]
fn truncated_archive_leaves_no_staging() {
    let d = tempfile::tempdir().unwrap();
    let tar = tar_bytes(&[("a.txt", "A".repeat(64 * 1024).as_bytes())]);
    let gz = wrap(Codec::Gz, &tar);
    let src = write(d.path(), "broken.tar.gz", &gz[..gz.len() / 2]);
    let err = smart(&src).unwrap_err();
    assert_eq!(err.code, Code::IoError, "{err}");
    assert_eq!(ls(d.path()), ["broken.tar.gz"]);
}

#[test]
fn non_archive_is_unsupported_input() {
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "photo.png", b"not an archive");
    assert_eq!(smart(&src).unwrap_err().code, Code::UnsupportedInput);
    assert_eq!(ls(d.path()), ["photo.png"]);
    let missing = smart(&d.path().join("nope.zip")).unwrap_err();
    assert_eq!(missing.code, Code::NotFound);
}

#[test]
fn traversal_entries_abort_and_leave_nothing() {
    for name in ["../evil.txt", "/abs.txt", "a/../../evil.txt"] {
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "bad.tar", &raw_tar(name, b"x"));
        let err = smart(&src).unwrap_err();
        assert!(err.message.contains("unsafe entry path"), "{name}: {err}");
        assert_eq!(ls(d.path()), ["bad.tar"], "{name}");
        assert!(!d.path().parent().unwrap().join("evil.txt").exists());
    }
    let d = tempfile::tempdir().unwrap();
    let src = write(
        d.path(),
        "bad.zip",
        &zip_bytes(&[("../evil.txt", b"x")], None),
    );
    assert!(smart(&src).is_err());
    assert_eq!(ls(d.path()), ["bad.zip"]);
}

#[test]
fn links_are_skipped_with_a_warning() {
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(1);
    h.set_mode(0o644);
    b.append_data(&mut h, "real.txt", &b"r"[..]).unwrap();
    let mut l = tar::Header::new_gnu();
    l.set_entry_type(tar::EntryType::Symlink);
    l.set_size(0);
    b.append_link(&mut l, "link", "/etc/passwd").unwrap();
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "l.tar", &b.into_inner().unwrap());
    let p = Progress::new();
    let req = ExtractRequest {
        source: src,
        ..Default::default()
    };
    let out = extract(&req, &p).unwrap();
    assert_eq!(out.output, d.path().join("real.txt"));
    assert!(
        p.warnings()
            .iter()
            .any(|w| w.contains("1 symbolic/hard link"))
    );
}

#[test]
fn cancel_aborts_without_leftovers() {
    let d = tempfile::tempdir().unwrap();
    let tar = tar_bytes(&[("a.txt", b"A"), ("b.txt", b"B")]);
    let src = write(d.path(), "c.tar.zst", &wrap(Codec::Zst, &tar));
    let p = Progress::new();
    p.cancel();
    let req = ExtractRequest {
        source: src,
        ..Default::default()
    };
    assert_eq!(extract(&req, &p).unwrap_err().code, Code::Aborted);
    assert_eq!(ls(d.path()), ["c.tar.zst"]);
}

#[test]
fn explicit_destination_respects_overwrite() {
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "o.zip", &zip_bytes(&[("f.txt", b"new")], None));
    let out = d.path().join("out");
    write(&out, "f.txt", b"old");
    let mut req = ExtractRequest {
        source: src,
        dest: Some(out.clone()),
        ..Default::default()
    };
    let err = extract(&req, &Progress::new()).unwrap_err();
    assert_eq!(err.code, Code::IoError, "{err}");
    assert_eq!(read(out.join("f.txt")), "old");
    req.overwrite = true;
    assert_eq!(extract(&req, &Progress::new()).unwrap().output, out);
    assert_eq!(read(out.join("f.txt")), "new");
}

#[test]
fn encrypted_zip_needs_the_password() {
    let d = tempfile::tempdir().unwrap();
    let z = zip_bytes(&[("s.txt", b"secret")], Some("hunter2"));
    let src = write(d.path(), "s.zip", &z);
    assert_eq!(smart(&src).unwrap_err().code, Code::BadRequest);
    let mut req = ExtractRequest {
        source: src.clone(),
        password: Some("wrong".into()),
        ..Default::default()
    };
    assert_eq!(
        extract(&req, &Progress::new()).unwrap_err().code,
        Code::BadRequest
    );
    req.password = Some("hunter2".into());
    let out = extract(&req, &Progress::new()).unwrap();
    assert_eq!(read(out.output), "secret");
    assert_eq!(ls(d.path()), ["s.txt", "s.zip"]);
}

#[test]
fn seven_z_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let src_dir = d.path().join("src");
    write(&src_dir, "a.txt", b"A");
    write(&src_dir, "sub/b.txt", b"B");
    let archive = d.path().join("pack.7z");
    sevenz_rust2::compress_to_path(&src_dir, &archive).unwrap();
    fs::remove_dir_all(&src_dir).unwrap();
    let out = smart(&archive).unwrap();
    assert_eq!(out.format, Format::SevenZ);
    assert_eq!(read(out.output.join("sub/b.txt")), "B");
}

#[test]
fn multi_block_xz_uses_the_parallel_reader() {
    use std::io::Write;
    let big: Vec<u8> = (0..4u32 << 20).map(|i| (i % 251) as u8).collect();
    let tar = tar_bytes(&[("big.bin", &big)]);
    let mut opts = lzma_rust2::XzOptions::with_preset(0);
    opts.set_block_size(std::num::NonZeroU64::new(1 << 20));
    let mut w = lzma_rust2::XzWriter::new(Vec::new(), opts).unwrap();
    w.write_all(&tar).unwrap();
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "blocks.tar.xz", &w.finish().unwrap());
    let blocks = lzma_rust2::XzReaderMt::new(fs::File::open(&src).unwrap(), true, 2)
        .unwrap()
        .block_count();
    assert!(blocks > 1, "fixture should be multi-block, got {blocks}");
    let p = Progress::new();
    let req = ExtractRequest {
        source: src.clone(),
        ..Default::default()
    };
    let out = extract(&req, &p).unwrap();
    assert_eq!(fs::read(out.output).unwrap(), big);
    let (done, total) = p.snapshot();
    assert!(done > 0 && done <= total, "progress {done}/{total}");
}

#[test]
fn file_mtimes_are_restored() {
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "m.tar", &tar_bytes(&[("f.txt", b"f")]));
    let out = smart(&src).unwrap().output;
    let mtime = fs::metadata(out).unwrap().modified().unwrap();
    let secs = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(secs, 1_700_000_000);
}

#[cfg(unix)]
#[test]
fn read_only_dirs_still_extract_and_clean_up() {
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Directory);
    h.set_mode(0o555);
    h.set_size(0);
    b.append_data(&mut h, "ro/", &b""[..]).unwrap();
    let mut f = tar::Header::new_gnu();
    f.set_mode(0o444);
    f.set_size(1);
    b.append_data(&mut f, "ro/f.txt", &b"f"[..]).unwrap();
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "ro.tar", &b.into_inner().unwrap());
    let out = smart(&src).unwrap().output;
    assert_eq!(read(out.join("f.txt")), "f");
}
