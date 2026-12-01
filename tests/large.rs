//! Over-4 GiB round trips: zip64 sizes, a huge 7z entry, and split sets of both. Slow and
//! disk-hungry (~5 GiB written per format), so ignored by default:
//!
//!     cargo test --release --test large -- --ignored
mod common;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use common::*;
use handy::Progress;
use handy::compress::{CompressRequest, compress};
use handy::extract::{ExtractRequest, extract};

const BIG: u64 = (4 << 30) + (512 << 20); // 4.5 GiB, past every 32-bit size field

/// huge/{zeros.img (sparse, 4.5 GiB), after.txt}: the small file lands after the big one.
fn big_tree(dir: &Path) -> PathBuf {
    let root = dir.join("huge");
    fs::create_dir_all(&root).unwrap();
    let f = fs::File::create(root.join("zeros.img")).unwrap();
    f.set_len(BIG).unwrap();
    write(&root, "after.txt", b"written after the big one");
    root
}

fn check(root: &Path) {
    let mut f = fs::File::open(root.join("zeros.img")).unwrap();
    assert_eq!(f.metadata().unwrap().len(), BIG);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        assert!(buf[..n].iter().all(|&b| b == 0), "corrupt data");
    }
    assert_eq!(read(root.join("after.txt")), "written after the big one");
}

#[test]
#[ignore = "writes ~15 GiB; run with --release -- --ignored"]
fn over_4gib_round_trips() {
    // Under target/, not /tmp: tmpfs or a small /tmp can't hold the extracted copies.
    let d = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = big_tree(d.path());
    for (ext, split) in [
        ("zip", None),
        ("zip", Some(64 << 10)),
        ("7z", Some(64 << 10)),
        ("tar.zst", None),
    ] {
        let req = CompressRequest {
            sources: vec![src.clone()],
            output: Some(d.path().join(format!("huge.{ext}"))),
            split,
            overwrite: true,
            ..Default::default()
        };
        let out = compress(&req, &Progress::new()).unwrap();
        let dest = d.path().join("out");
        let req = ExtractRequest {
            source: out.output.clone(),
            dest: Some(dest.clone()),
            ..Default::default()
        };
        extract(&req, &Progress::new()).unwrap_or_else(|e| panic!("{ext} {split:?}: {e}"));
        check(&dest.join("huge"));
        fs::remove_dir_all(&dest).unwrap();
        for p in out.parts.iter().chain([&out.output]) {
            let _ = fs::remove_file(p);
        }
    }
}
