//! Interop with the 7-Zip binary: split sets it makes extract natively (no 7z needed at
//! run time), and it accepts the split sets handy makes. Skips when 7z isn't installed.
mod common;

use std::fs;
use std::process::Command;

use common::*;
use handy::compress::{CompressRequest, compress};
use handy::external::SEVEN_ZIP;
use handy::extract::{ExtractRequest, extract};
use handy::format::Format;
use handy::{Code, Progress};

fn seven_zip() -> Option<String> {
    let bin = SEVEN_ZIP.find();
    if bin.is_none() {
        eprintln!("skipping: no 7z on PATH");
    }
    bin
}

/// data/{a.bin, b.txt} packed as split.7z.001, .002, ... (64 KiB volumes).
/// 300 KB of incompressible bytes, so even LZMA output spans several 64 KiB parts.
fn split_set_data() -> Vec<u8> {
    noise(300_000)
}

fn split_set(dir: &std::path::Path, bin: &str) -> Vec<u8> {
    let data = split_set_data();
    write(dir, "data/a.bin", &data);
    write(dir, "data/b.txt", b"bee");
    let ok = Command::new(bin)
        .current_dir(dir)
        .args(["a", "-v64k", "-mx=0", "split.7z", "data"])
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "7z failed to build the fixture");
    fs::remove_dir_all(dir.join("data")).unwrap();
    data
}

#[test]
fn split_7z_from_7zip_extracts_natively() {
    let Some(bin) = seven_zip() else { return };
    let d = tempfile::tempdir().unwrap();
    let data = split_set(d.path(), &bin);
    let req = ExtractRequest {
        source: d.path().join("split.7z.001"),
        ..Default::default()
    };
    let out = extract(&req, &Progress::new()).unwrap();
    assert_eq!(out.format, Format::SevenZ);
    assert_eq!(out.output, d.path().join("data"));
    assert_eq!(out.entries, 2);
    assert_eq!(fs::read(out.output.join("a.bin")).unwrap(), data);
    assert!(!ls(d.path()).iter().any(|n| n.contains("handy-partial")));
}

#[test]
fn missing_volume_is_reported_before_running() {
    let Some(bin) = seven_zip() else { return };
    let d = tempfile::tempdir().unwrap();
    split_set(d.path(), &bin);
    fs::remove_file(d.path().join("split.7z.002")).unwrap();
    let req = ExtractRequest {
        source: d.path().join("split.7z.001"),
        ..Default::default()
    };
    let err = extract(&req, &Progress::new()).unwrap_err();
    assert_eq!(err.code, Code::BadRequest);
    assert_eq!(err.detail.as_deref(), Some("split.7z.002"));
}

#[test]
fn handy_binary_needs_no_7z_on_path() {
    let Some(bin) = seven_zip() else { return };
    let d = tempfile::tempdir().unwrap();
    let data = split_set(d.path(), &bin);
    let o = Command::new(env!("CARGO_BIN_EXE_handy"))
        .current_dir(d.path())
        .env("PATH", "")
        .env_remove("ProgramFiles")
        .args(["x", "split.7z.003", "--json"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(fs::read(d.path().join("data/a.bin")).unwrap(), data);
}

#[test]
fn seven_zip_reads_handy_split_sets() {
    let Some(bin) = seven_zip() else { return };
    for ext in ["7z", "zip"] {
        let d = tempfile::tempdir().unwrap();
        let data = split_set_data();
        write(d.path(), "data/a.bin", &data);
        let req = CompressRequest {
            sources: vec![d.path().join("data")],
            output: Some(d.path().join(format!("h.{ext}"))),
            split: Some(64 << 10),
            ..Default::default()
        };
        let out = compress(&req, &Progress::new()).unwrap();
        assert!(out.parts.len() > 2, "{ext}");
        let o = Command::new(&bin)
            .current_dir(d.path())
            .args(["x", "-y", "-ofrom7z"])
            .arg(&out.parts[0])
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{ext}: {}",
            String::from_utf8_lossy(&o.stdout)
        );
        assert_eq!(
            fs::read(d.path().join("from7z/data/a.bin")).unwrap(),
            data,
            "{ext}"
        );
    }
}

#[test]
fn cancel_cleans_up_a_split_extract() {
    let Some(bin) = seven_zip() else { return };
    let d = tempfile::tempdir().unwrap();
    split_set(d.path(), &bin);
    let p = Progress::new();
    p.cancel();
    let req = ExtractRequest {
        source: d.path().join("split.7z.001"),
        ..Default::default()
    };
    assert_eq!(extract(&req, &p).unwrap_err().code, Code::Aborted);
    assert!(
        !ls(d.path())
            .iter()
            .any(|n| n.contains("handy-partial") || n == "data")
    );
}
