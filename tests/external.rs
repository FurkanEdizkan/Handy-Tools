//! Split 7z through the system 7z. Skips when 7z isn't installed.
mod common;

use std::fs;
use std::process::Command;

use common::*;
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
fn split_set(dir: &std::path::Path, bin: &str) -> Vec<u8> {
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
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
fn split_7z_extracts_through_7z() {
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
fn cancel_kills_the_tool_and_cleans_up() {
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
