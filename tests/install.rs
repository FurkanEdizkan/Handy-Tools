//! install.sh, offline: help, banner, and the uninstall paths (no network needed).
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh");

/// Run install.sh with a sandboxed HOME/XDG dirs and stdin closed.
fn install_sh(home: &Path, args: &[&str], setsid: bool) -> Output {
    let mut cmd = if setsid {
        let mut c = Command::new("setsid");
        c.args(["sh", SCRIPT]);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg(SCRIPT);
        c
    };
    cmd.args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn touch(p: &Path) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, b"x").unwrap();
}

#[test]
fn help_works_offline_and_mentions_handy() {
    let home = tempfile::tempdir().unwrap();
    let o = install_sh(home.path(), &["--help"], false);
    assert!(o.status.success());
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.contains("handy mcp") && out.contains("--with-skill"),
        "{out}"
    );
    assert!(!out.contains('\x1b'), "NO_COLOR output must be plain");
}

#[test]
fn uninstall_removes_handy_legacy_binaries_skill_and_old_config() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let bin = h.join("bin");
    for b in ["handy", "htools", "htoolsd", "htools-mcp", "htools-gui"] {
        touch(&bin.join(b));
    }
    let keep = bin.join("other-tool");
    touch(&keep);
    let skill = h.join(".claude/skills/handy/SKILL.md");
    touch(&skill);
    let other_skill = h.join(".claude/skills/other/SKILL.md");
    touch(&other_skill);
    touch(&h.join(".config/handy-tools/config.yaml"));
    touch(&h.join(".cache/handy-tools/x"));

    let o = install_sh(
        h,
        &["--uninstall", "--yes", "--dir", bin.to_str().unwrap()],
        false,
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let left: Vec<_> = fs::read_dir(&bin)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, ["other-tool"]);
    assert!(!skill.exists() && !skill.parent().unwrap().exists());
    assert!(other_skill.exists(), "other skills are untouched");
    assert!(!h.join(".config/handy-tools").exists());
    assert!(!h.join(".cache/handy-tools").exists());
}

#[test]
fn uninstall_without_a_terminal_or_yes_changes_nothing() {
    if Command::new("setsid").arg("true").status().is_err() {
        eprintln!("skipping: no setsid to detach from the terminal");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    touch(&bin.join("handy"));
    let o = install_sh(
        home.path(),
        &["--uninstall", "--dir", bin.to_str().unwrap()],
        true,
    );
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--yes"));
    assert!(bin.join("handy").exists());
}

#[test]
fn unknown_flags_fail_and_no_gui_is_accepted() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        install_sh(home.path(), &["--bogus"], false).status.code(),
        Some(2)
    );
    let o = install_sh(home.path(), &["--no-gui", "--help"], false);
    assert!(o.status.success());
}
