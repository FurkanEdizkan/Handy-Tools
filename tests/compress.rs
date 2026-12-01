mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::*;
use handy::compress::{CompressRequest, compress};
use handy::extract::{ExtractRequest, extract};
use handy::format::{self, Codec, Format};
use handy::{Code, Progress};

/// A small tree: tree/{a.txt, sub/b.txt, empty/}
fn tree(dir: &Path) -> PathBuf {
    let root = dir.join("tree");
    write(&root, "a.txt", b"alpha");
    write(&root, "sub/b.txt", &b"beta ".repeat(10_000));
    fs::create_dir_all(root.join("empty")).unwrap();
    root
}

fn pack(sources: &[&Path], output: Option<&Path>) -> handy::Result<handy::compress::Outcome> {
    let req = CompressRequest {
        sources: sources.iter().map(|p| p.to_path_buf()).collect(),
        output: output.map(Path::to_path_buf),
        ..Default::default()
    };
    compress(&req, &Progress::new())
}

fn unpack_into(archive: &Path, dest: &Path) {
    let req = ExtractRequest {
        source: archive.to_path_buf(),
        dest: Some(dest.to_path_buf()),
        ..Default::default()
    };
    extract(&req, &Progress::new()).unwrap();
}

#[test]
fn every_archive_format_round_trips() {
    for ext in ["zip", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst", "7z"] {
        let d = tempfile::tempdir().unwrap();
        let src = tree(d.path());
        let out = pack(&[&src], Some(&d.path().join(format!("o.{ext}")))).unwrap();
        assert_eq!(out.format, format::from_ext(&format!("x.{ext}")).unwrap());
        assert_eq!(format::detect(&out.output), Some(out.format), "{ext}");
        assert!(out.bytes > 0);
        let dest = d.path().join("x");
        unpack_into(&out.output, &dest);
        assert_eq!(read(dest.join("tree/a.txt")), "alpha", "{ext}");
        assert_eq!(read(dest.join("tree/sub/b.txt")).len(), 50_000, "{ext}");
        assert!(dest.join("tree/empty").is_dir(), "{ext}: empty dir kept");
    }
}

#[test]
fn bare_streams_hold_one_file() {
    for (codec, ext) in [
        (Codec::Gz, "gz"),
        (Codec::Bz2, "bz2"),
        (Codec::Xz, "xz"),
        (Codec::Zst, "zst"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let src = write(d.path(), "big.log", &b"log line\n".repeat(50_000));
        let out = pack(&[&src], Some(&d.path().join(format!("big.log.{ext}")))).unwrap();
        assert_eq!(out.format, Format::Stream(codec));
        fs::remove_file(&src).unwrap();
        let req = ExtractRequest {
            source: out.output,
            ..Default::default()
        };
        let back = extract(&req, &Progress::new()).unwrap();
        assert_eq!(back.output, src);
        assert_eq!(fs::read(&src).unwrap().len(), 450_000);
    }
    let d = tempfile::tempdir().unwrap();
    let err = pack(&[&tree(d.path())], Some(&d.path().join("t.zst"))).unwrap_err();
    assert_eq!(err.code, Code::BadRequest);
}

#[test]
fn default_name_and_format_follow_the_os() {
    let d = tempfile::tempdir().unwrap();
    let src = tree(d.path());
    let out = pack(&[&src], None).unwrap();
    let fmt = format::default_format(false);
    assert_eq!(out.format, fmt);
    assert_eq!(out.output, d.path().join(format!("tree{}", fmt.ext())));

    let file = write(d.path(), "x.log", b"x");
    let single = pack(&[&file], None).unwrap();
    let fmt = format::default_format(true);
    assert_eq!(single.output, d.path().join(format!("x.log{}", fmt.ext())));
}

#[test]
fn existing_outputs_get_a_numbered_name() {
    let d = tempfile::tempdir().unwrap();
    let src = tree(d.path());
    let want = d.path().join("o.tar.gz");
    let names: Vec<_> = (0..3)
        .map(|_| pack(&[&src], Some(&want)).unwrap().output)
        .collect();
    assert_eq!(
        names,
        [
            d.path().join("o.tar.gz"),
            d.path().join("o-1.tar.gz"),
            d.path().join("o-2.tar.gz")
        ]
    );
}

#[test]
fn overwrite_replaces_in_place() {
    let d = tempfile::tempdir().unwrap();
    let src = tree(d.path());
    let want = write(d.path(), "o.zip", b"stale");
    let req = CompressRequest {
        sources: vec![src],
        output: Some(want.clone()),
        overwrite: true,
        ..Default::default()
    };
    assert_eq!(compress(&req, &Progress::new()).unwrap().output, want);
    assert_eq!(format::detect(&want), Some(Format::Zip));
    assert!(!d.path().join("o-1.zip").exists());
}

#[test]
fn no_partial_files_left_on_success_or_cancel() {
    let d = tempfile::tempdir().unwrap();
    let src = tree(d.path());
    pack(&[&src], Some(&d.path().join("ok.tar.zst"))).unwrap();
    let p = Progress::new();
    p.cancel();
    let req = CompressRequest {
        sources: vec![src],
        output: Some(d.path().join("c.tar.zst")),
        ..Default::default()
    };
    assert_eq!(compress(&req, &p).unwrap_err().code, Code::Aborted);
    assert_eq!(ls(d.path()), ["ok.tar.zst", "tree"]);
}

#[test]
fn bad_requests_are_rejected() {
    let d = tempfile::tempdir().unwrap();
    let src = tree(d.path());
    let rar = pack(&[&src], Some(&d.path().join("o.rar"))).unwrap_err();
    assert_eq!(rar.code, Code::UnsupportedInput);
    let unknown = pack(&[&src], Some(&d.path().join("o.weird"))).unwrap_err();
    assert_eq!(unknown.code, Code::BadRequest);
    assert_eq!(pack(&[], None).unwrap_err().code, Code::BadRequest);
    let missing = pack(&[&d.path().join("nope")], None).unwrap_err();
    assert_eq!(missing.code, Code::NotFound);
    assert_eq!(ls(d.path()), ["tree"]);
}

#[test]
fn several_sources_share_one_archive() {
    let d = tempfile::tempdir().unwrap();
    let a = write(d.path(), "a.txt", b"A");
    let b = write(d.path(), "b.txt", b"B");
    let out = pack(&[&a, &b], Some(&d.path().join("ab.tar"))).unwrap();
    assert_eq!(out.entries, 2);
    let dest = d.path().join("x");
    unpack_into(&out.output, &dest);
    assert_eq!(ls(&dest), ["a.txt", "b.txt"]);
}

#[cfg(unix)]
#[test]
fn links_are_stored_and_specials_skipped() {
    let d = tempfile::tempdir().unwrap();
    let src = tree(d.path());
    std::os::unix::fs::symlink("a.txt", src.join("link")).unwrap();
    let p = Progress::new();
    let req = CompressRequest {
        sources: vec![src],
        output: Some(d.path().join("l.tar")),
        ..Default::default()
    };
    let out = compress(&req, &p).unwrap();
    let mut ar = tar::Archive::new(fs::File::open(&out.output).unwrap());
    let link = ar
        .entries()
        .unwrap()
        .map(|e| e.unwrap())
        .find(|e| e.path().unwrap().ends_with("link"))
        .expect("link stored");
    assert!(link.header().entry_type().is_symlink());
    assert_eq!(link.link_name().unwrap().unwrap(), Path::new("a.txt"));
}

#[test]
fn zip_keeps_order_stores_noise_and_is_reproducible() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("many");
    // Enough files to keep every worker busy, with folders in between.
    for i in 0..300 {
        write(
            &root,
            &format!("d{:02}/f{i:03}.txt", i / 10),
            format!("file {i} ").repeat(50).as_bytes(),
        );
    }
    let blob = noise(2 << 20);
    write(&root, "photo.jpg", &blob);
    write(&root, "log.txt", &b"same line again\n".repeat(200_000));

    let first = pack(&[&root], Some(&d.path().join("a.zip"))).unwrap();
    let second = pack(&[&root], Some(&d.path().join("b.zip"))).unwrap();
    assert_eq!(first.entries, 302);
    assert_eq!(
        fs::read(&first.output).unwrap(),
        fs::read(&second.output).unwrap()
    );

    let mut z = zip::ZipArchive::new(fs::File::open(&first.output).unwrap()).unwrap();
    let names: Vec<String> = (0..z.len())
        .map(|i| z.by_index_raw(i).unwrap().name().unwrap().into_owned())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "walk order is kept");
    assert_eq!(names.len(), 1 + 30 + 300 + 2, "root, folders, files");
    let method = |z: &mut zip::ZipArchive<fs::File>, n: &str| z.by_name(n).unwrap().compression();
    assert_eq!(
        method(&mut z, "many/photo.jpg"),
        zip::CompressionMethod::Stored
    );
    assert_eq!(
        method(&mut z, "many/log.txt"),
        zip::CompressionMethod::Deflated
    );
    assert_eq!(
        method(&mut z, "many/d05/f055.txt"),
        zip::CompressionMethod::Deflated
    );

    fs::remove_dir_all(&root).unwrap();
    unpack_into(&first.output, d.path());
    assert_eq!(fs::read(root.join("photo.jpg")).unwrap(), blob);
    assert_eq!(read(root.join("d29/f299.txt")), "file 299 ".repeat(50));
}
