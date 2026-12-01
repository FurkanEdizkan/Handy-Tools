//! Lives in its own test binary because it empties PATH for the whole process.
mod common;

use common::*;
use handy::Code;
use handy::extract::{ExtractRequest, extract};

#[test]
fn rar_without_any_tool_is_missing_binary_with_a_hint() {
    // SAFETY: the only test in this binary, so nothing reads the environment concurrently.
    unsafe {
        std::env::set_var("PATH", "");
        std::env::remove_var("ProgramFiles"); // Windows: hides %ProgramFiles%\7-Zip too
    }
    let d = tempfile::tempdir().unwrap();
    let src = write(d.path(), "x.rar", b"Rar!\x1a\x07\x00 not really");
    let req = ExtractRequest {
        source: src,
        ..Default::default()
    };
    let err = extract(&req, &handy::Progress::new()).unwrap_err();
    assert_eq!(err.code, Code::MissingBinary, "{err}");
    assert!(err.detail.is_some_and(|h| !h.is_empty()));
    assert_eq!(ls(d.path()), ["x.rar"], "staging cleaned up");
}
