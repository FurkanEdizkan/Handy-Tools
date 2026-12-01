//! Drive `handy mcp` over stdio with raw JSON-RPC, like an MCP client would.
mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use common::*;
use serde_json::{Value, json};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn start(args: &[&str]) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_handy"))
            .arg("mcp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut c = Client {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let init = c.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" }
            }),
        );
        assert_eq!(init["serverInfo"]["name"], "handy-tools");
        c.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        c
    }

    fn send(&mut self, msg: Value) {
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Send a request and return its `result`, skipping notifications.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "server closed"
            );
            let msg: Value = serde_json::from_str(&line).unwrap();
            if msg["id"] == id {
                assert!(msg["error"].is_null(), "protocol error: {msg}");
                return msg["result"].clone();
            }
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        let r = self.request("tools/call", json!({ "name": tool, "arguments": args }));
        let mut s = r["structuredContent"].clone();
        s["_is_error"] = r["isError"].clone();
        s
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn lists_the_four_tools() {
    let mut c = Client::start(&[]);
    let tools = c.request("tools/list", json!({}));
    let mut names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "archive_compress",
            "archive_extract",
            "archive_list",
            "doctor"
        ]
    );
}

#[test]
fn compress_list_extract_round_trip() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "proj/a.txt", b"A");
    write(d.path(), "proj/sub/b.txt", b"B");
    let mut c = Client::start(&[]);

    let out = d.path().join("proj.tar.zst");
    let r = c.call(
        "archive_compress",
        json!({ "sources": [d.path().join("proj")], "output": out }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["format"], "tar.zst");
    assert_eq!(r["entries"], 2);

    let l = c.call("archive_list", json!({ "source": out, "limit": 1 }));
    assert_eq!(l["total_entries"], 4, "{l}"); // proj/, a.txt, sub/, b.txt
    assert_eq!(l["truncated"], true);

    std::fs::remove_dir_all(d.path().join("proj")).unwrap();
    let x = c.call("archive_extract", json!({ "source": out }));
    assert_eq!(x["ok"], true, "{x}");
    assert_eq!(read(d.path().join("proj/sub/b.txt")), "B");
}

#[test]
fn split_compress_then_extract_from_the_first_part() {
    let d = tempfile::tempdir().unwrap();
    let blob = noise(200_000);
    write(d.path(), "media/clip.bin", &blob);
    let mut c = Client::start(&[]);
    let r = c.call(
        "archive_compress",
        json!({
            "sources": [d.path().join("media")],
            "output": d.path().join("media.zip"),
            "split": "64K",
        }),
    );
    assert_eq!(r["ok"], true, "{r}");
    let parts = r["parts"].as_array().unwrap().clone();
    assert!(parts.len() >= 3, "{r}");

    let l = c.call("archive_list", json!({ "source": parts[0] }));
    assert_eq!(l["volumes"].as_array().unwrap().len(), parts.len(), "{l}");

    std::fs::remove_dir_all(d.path().join("media")).unwrap();
    let x = c.call("archive_extract", json!({ "source": parts[0] }));
    assert_eq!(x["ok"], true, "{x}");
    assert_eq!(
        std::fs::read(d.path().join("media/clip.bin")).unwrap(),
        blob
    );

    let bad = c.call(
        "archive_compress",
        json!({ "sources": [d.path().join("media")], "split": "tiny" }),
    );
    assert_eq!(bad["_is_error"], true);
    assert_eq!(bad["error"]["code"], "BAD_REQUEST");
}

#[test]
fn failures_are_tool_errors_not_protocol_errors() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "notes.txt", b"plain");
    let mut c = Client::start(&[]);
    let r = c.call(
        "archive_extract",
        json!({ "source": d.path().join("notes.txt") }),
    );
    assert_eq!(r["_is_error"], true);
    assert_eq!(r["ok"], false);
    assert_eq!(r["error"]["code"], "UNSUPPORTED_INPUT");
    let bad = c.call(
        "archive_compress",
        json!({ "sources": [d.path()], "format": "nope" }),
    );
    assert_eq!(bad["error"]["code"], "BAD_REQUEST");
}

#[test]
fn allow_roots_confine_every_path() {
    let d = tempfile::tempdir().unwrap();
    let inside = d.path().join("in");
    write(&inside, "a.txt", b"A");
    let root = inside.to_str().unwrap().to_owned();
    let mut c = Client::start(&["--allow-roots", &root]);
    let ok = c.call(
        "archive_compress",
        json!({ "sources": [inside.join("a.txt")], "output": inside.join("a.zip") }),
    );
    assert_eq!(ok["ok"], true, "{ok}");
    let escape = c.call(
        "archive_compress",
        json!({ "sources": [inside.join("a.txt")], "output": d.path().join("out.zip") }),
    );
    assert_eq!(escape["error"]["code"], "PERMISSION_DENIED");
    assert!(!d.path().join("out.zip").exists());
}

#[test]
fn doctor_reports_tools() {
    let mut c = Client::start(&[]);
    let r = c.call("doctor", json!({}));
    assert_eq!(r["ok"], true);
    assert_eq!(r["tools"].as_array().unwrap().len(), 2);
}
