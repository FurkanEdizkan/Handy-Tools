mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::*;

fn handy(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_handy"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(o)))
}

#[test]
fn folder_round_trips_through_the_shorthand() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "photos/a.txt", b"A");
    let c = handy(d.path(), &["photos", "--json"]);
    assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
    let out = json(&c);
    assert_eq!(out["ok"], true);
    assert_eq!(out["action"], "compress");
    let archive = out["output"].as_str().unwrap().to_owned();
    assert!(Path::new(&archive).is_absolute());

    let x = handy(d.path(), &[&archive, "--json"]);
    let out = json(&x);
    assert_eq!(out["action"], "extract");
    assert_eq!(out["entries"], 1);
    assert_eq!(
        read(Path::new(out["output"].as_str().unwrap()).join("a.txt")),
        "A"
    );
}

#[test]
fn plain_output_is_just_the_path() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "f.txt", b"f");
    let o = handy(d.path(), &["c", "f.txt", "-o", "f.zip"]);
    assert!(o.status.success());
    // Compare resolved paths: macOS temp dirs live behind the /var -> /private/var link.
    let printed = std::fs::canonicalize(stdout(&o).trim()).unwrap();
    assert_eq!(
        printed,
        std::fs::canonicalize(d.path().join("f.zip")).unwrap()
    );
}

#[test]
fn split_compress_and_extract_by_relative_part_name() {
    let d = tempfile::tempdir().unwrap();
    let blob = noise(300_000);
    write(d.path(), "data/blob.bin", &blob);
    write(d.path(), "data/x.txt", b"x");
    let c = handy(
        d.path(),
        &["c", "data", "-o", "set.tar", "--split", "64K", "--json"],
    );
    let out = json(&c);
    assert_eq!(out["ok"], true, "{out}");
    let parts = out["parts"].as_array().unwrap();
    assert!(parts.len() >= 4, "{out}");
    assert_eq!(out["output"], parts[0]);
    assert!(parts[0].as_str().unwrap().ends_with("set.tar.001"));

    std::fs::remove_dir_all(d.path().join("data")).unwrap();
    let x = handy(d.path(), &["x", "set.tar.002", "--json"]); // relative, not the first part
    assert_eq!(json(&x)["ok"], true, "{}", stdout(&x));
    assert_eq!(std::fs::read(d.path().join("data/blob.bin")).unwrap(), blob);

    let bad = handy(d.path(), &["c", "data", "--split", "lots"]);
    assert_eq!(bad.status.code(), Some(1));
    let wrong_verb = handy(d.path(), &["x", "set.tar.001", "--split", "1G"]);
    assert_eq!(wrong_verb.status.code(), Some(1));
}

#[test]
fn non_archive_file_is_exit_1_with_a_hint() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "notes.txt", b"plain");
    let o = handy(d.path(), &["notes.txt"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("handy c notes.txt"));
    let j = json(&handy(d.path(), &["notes.txt", "--json"]));
    assert_eq!(j["error"]["code"], "UNSUPPORTED_INPUT");
}

#[test]
fn errors_map_to_exit_codes() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(handy(d.path(), &["nope"]).status.code(), Some(1));
    let o = handy(d.path(), &["x", "nope.zip", "--json"]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(json(&o)["error"]["code"], "NOT_FOUND");
    assert_eq!(
        handy(d.path(), &["c", "x", "-l", "12"]).status.code(),
        Some(1)
    );
    assert_eq!(
        handy(d.path(), &["x", "a.zip", "-f", "zip"]).status.code(),
        Some(1)
    );
    assert_eq!(handy(d.path(), &["c"]).status.code(), Some(1));
}

#[test]
fn list_reports_entries_and_truncation() {
    let d = tempfile::tempdir().unwrap();
    let z = zip_bytes(&[("a.txt", b"aa"), ("b/", b""), ("b/c.txt", b"ccc")], None);
    write(d.path(), "z.zip", &z);
    let j = json(&handy(d.path(), &["ls", "z.zip", "--json", "--limit", "2"]));
    assert_eq!(j["format"], "zip");
    assert_eq!(j["total_entries"], 3);
    assert_eq!(j["total_size"], 5);
    assert_eq!(j["truncated"], true);
    assert_eq!(j["entries"][0]["name"], "a.txt");
    let human = stdout(&handy(d.path(), &["ls", "z.zip"]));
    assert!(
        human.contains("b/c.txt") && human.contains("3 entries"),
        "{human}"
    );
}

#[test]
fn doctor_lists_optional_tools() {
    let d = tempfile::tempdir().unwrap();
    let j = json(&handy(d.path(), &["doctor", "--json"]));
    let names: Vec<_> = j["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["unrar", "7z"]);
}

#[test]
fn help_and_version() {
    let d = tempfile::tempdir().unwrap();
    assert!(stdout(&handy(d.path(), &["help"])).contains("usage:"));
    assert!(stdout(&handy(d.path(), &["x", "--help"])).contains("usage:"));
    assert!(stdout(&handy(d.path(), &["--version"])).starts_with("handy "));
}
