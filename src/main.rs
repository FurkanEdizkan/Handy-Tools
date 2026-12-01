use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use handy::compress::{self, CompressRequest};
use handy::external::TOOLS;
use handy::extract::{self, ExtractRequest};
use handy::format::{self, Format};
use handy::{Code, Error, Progress, hms, human, list};
use serde_json::{Value, json};

fn version() -> &'static str {
    option_env!("HANDY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

const USAGE: &str = "\
handy — extract and compress archives with one command

usage:
  handy                           open the file browser (TUI) on a terminal
  handy <archive>                 extract next to the archive (never overwrites)
  handy <folder>                  compress into <folder>.tar.zst (Linux), .tar.gz (macOS), .zip (Windows)
  handy x <archive> [-o DIR]      extract (into DIR instead of a fresh folder)
  handy c <path>... [-o FILE]     compress; the format follows FILE's extension
  handy c <path> -o F --split 2G  compress into parts F.001, F.002, ... (extract with handy x F.001)
  handy ls <archive>              list entries without extracting
  handy doctor                    show optional tools for RAR (unrar, 7z) and how to install them
  handy tui [DIR]                 open the file browser in DIR
  handy mcp [--allow-roots DIRS]  serve extract/compress/list/doctor over MCP (stdio)
  handy version | help

formats: zip, 7z, tar, tar.gz, tar.bz2, tar.xz, tar.zst, .gz/.bz2/.xz/.zst,
         split sets of any of them (x.7z.001, x.zip.001, ...); rar via unrar/7z

options:
  -o, --output PATH    extract: target directory · compress: output file
  -f, --format FMT     compress: force a format (tar.zst, zip, 7z, gz, ...)
  -l, --level 1-9      compress: 1 = fastest, 9 = smallest
      --split SIZE     compress: parts of SIZE (64K, 500M, 2G; 1024-based) named FILE.001, ...
      --password PW    extract/list: password for encrypted zip/7z/rar
      --overwrite      replace existing files instead of picking a free name
      --limit N        list: show at most N entries (default 1000)
      --json           print one JSON result object on stdout
  -q, --quiet          no progress line or warnings

exit codes: 0 ok · 1 bad input (UNSUPPORTED_INPUT, BAD_REQUEST, MISSING_BINARY)
            2 failed while running (IO_ERROR, PERMISSION_DENIED, NOT_FOUND, ABORTED)
";

#[derive(Default)]
struct Opts {
    json: bool,
    quiet: bool,
    output: Option<PathBuf>,
    format: Option<String>,
    level: Option<u32>,
    split: Option<u64>,
    password: Option<String>,
    overwrite: bool,
    limit: Option<usize>,
    paths: Vec<PathBuf>,
    /// Flags given, to reject ones a verb doesn't take.
    seen: Vec<&'static str>,
}

impl Opts {
    fn reject(&self, verb: &str, flags: &[&str]) -> Result<(), Error> {
        match self.seen.iter().find(|f| flags.contains(f)) {
            Some(f) => Err(bad(format!("`{verb}` doesn't take --{f}"))),
            None => Ok(()),
        }
    }
}

fn bad(msg: impl Into<String>) -> Error {
    Error::new(Code::BadRequest, msg).with_detail("run `handy help` for usage")
}

fn parse(args: Vec<OsString>) -> Result<Opts, Error> {
    use lexopt::prelude::*;
    let mut o = Opts::default();
    let mut p = lexopt::Parser::from_args(args);
    let err = |e: lexopt::Error| bad(e.to_string());
    while let Some(arg) = p.next().map_err(err)? {
        match arg {
            Long("json") => o.json = true,
            Short('q') | Long("quiet") => o.quiet = true,
            Long("overwrite") => {
                o.overwrite = true;
                o.seen.push("overwrite");
            }
            Short('o') | Long("output") | Long("out") => {
                o.output = Some(p.value().map_err(err)?.into());
                o.seen.push("output");
            }
            Short('f') | Long("format") => {
                o.format = Some(p.value().map_err(err)?.string().map_err(err)?);
                o.seen.push("format");
            }
            Short('l') | Long("level") => {
                let v: u32 = p.value().map_err(err)?.parse().map_err(err)?;
                if !(1..=9).contains(&v) {
                    return Err(bad("--level must be 1-9"));
                }
                o.level = Some(v);
                o.seen.push("level");
            }
            Long("split") => {
                let v = p.value().map_err(err)?.string().map_err(err)?;
                let n = handy::split::parse_size(&v).ok_or_else(|| {
                    bad(format!("--split: can't read size {v:?} (try 500M or 2G)"))
                })?;
                o.split = Some(n);
                o.seen.push("split");
            }
            Long("password") => {
                o.password = Some(p.value().map_err(err)?.string().map_err(err)?);
                o.seen.push("password");
            }
            Long("limit") => {
                o.limit = Some(p.value().map_err(err)?.parse().map_err(err)?);
                o.seen.push("limit");
            }
            Value(v) => o.paths.push(v.into()),
            other => return Err(err(other.unexpected())),
        }
    }
    Ok(o)
}

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let verb = args.first().and_then(|a| a.to_str()).map(str::to_owned);
    let verb = match verb.as_deref() {
        // Bare `handy` opens the TUI, but only for a person at a terminal: scripts and
        // agents (no TTY on stdin or stdout) get the help text instead of a hung screen.
        None if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() => {
            return tui(PathBuf::from("."));
        }
        Some("mcp") => return mcp(&args[1..]),
        Some("tui") => {
            let dir = args
                .get(1)
                .map_or_else(|| PathBuf::from("."), PathBuf::from);
            return tui(dir);
        }
        None | Some("help" | "-h" | "--help") => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("version" | "-V" | "--version") => {
            println!("handy {}", version());
            return ExitCode::SUCCESS;
        }
        Some(v @ ("x" | "extract" | "c" | "compress" | "ls" | "list" | "doctor")) => {
            let v = v.to_owned();
            args.remove(0);
            v
        }
        _ => String::new(), // `handy <path> [options]`
    };
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let json_requested = args.iter().any(|a| a == "--json");
    let result = parse(args).and_then(|o| dispatch(&verb, o));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if json_requested {
                println!("{}", json!({ "ok": false, "error": error_json(&e) }));
            } else {
                eprintln!("handy: error: {}", e.message);
                if let Some(d) = &e.detail {
                    eprintln!("  {d}");
                }
            }
            ExitCode::from(e.code.exit_code() as u8)
        }
    }
}

/// `handy mcp [--allow-roots DIR[,DIR...]]` — MCP over stdio. Without roots every path
/// the local user can reach is allowed (it runs as the user's own subprocess).
fn mcp(args: &[OsString]) -> ExitCode {
    let mut roots = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let a = a.to_string_lossy();
        let value = match a.split_once('=') {
            Some(("--allow-roots", v)) => Some(v.to_string()),
            None if a == "--allow-roots" => it.next().map(|v| v.to_string_lossy().into_owned()),
            _ => {
                eprintln!(
                    "handy mcp: unknown argument {a:?}\nusage: handy mcp [--allow-roots DIR[,DIR...]]"
                );
                return ExitCode::from(1);
            }
        };
        roots.extend(
            value
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        );
    }
    match handy::mcp::run(roots) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("handy mcp: {e}");
            ExitCode::from(2)
        }
    }
}

fn tui(dir: PathBuf) -> ExitCode {
    match handy::tui::run(dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("handy: error: {e}");
            ExitCode::from(2)
        }
    }
}

fn dispatch(verb: &str, o: Opts) -> Result<(), Error> {
    match verb {
        "x" | "extract" => {
            o.reject("extract", &["format", "level", "limit", "split"])?;
            let src = one_path(&o, "extract")?;
            run_extract(&o, src)
        }
        "c" | "compress" => {
            o.reject("compress", &["password", "limit"])?;
            if o.paths.is_empty() {
                return Err(bad("`compress` needs at least one path"));
            }
            run_compress(&o)
        }
        "ls" | "list" => {
            o.reject("list", &["output", "format", "level", "overwrite", "split"])?;
            let src = one_path(&o, "list")?;
            run_list(&o, src)
        }
        "doctor" => run_doctor(&o),
        _ => {
            // `handy <path>`: archive → extract, folder → compress.
            let src = one_path(&o, "handy")?;
            if src.is_dir() {
                o.reject("compress", &["password", "limit"])?;
                run_compress(&o)
            } else if src.is_file() {
                if format::detect(src).is_none() {
                    return Err(Error::new(
                        Code::UnsupportedInput,
                        format!("{} is not an archive", src.display()),
                    )
                    .with_detail(format!("to compress it, run: handy c {}", shell_quote(src))));
                }
                o.reject("extract", &["format", "level", "limit", "split"])?;
                run_extract(&o, src)
            } else {
                Err(bad(format!("no such file or command: {}", src.display())))
            }
        }
    }
}

fn one_path<'a>(o: &'a Opts, verb: &str) -> Result<&'a Path, Error> {
    match o.paths.as_slice() {
        [p] => Ok(p),
        [] => Err(bad(format!("`{verb}` needs a path"))),
        _ => Err(bad(format!("`{verb}` takes exactly one path"))),
    }
}

fn run_extract(o: &Opts, src: &Path) -> Result<(), Error> {
    let req = ExtractRequest {
        source: src.to_path_buf(),
        dest: o.output.clone(),
        password: o.password.clone(),
        overwrite: o.overwrite,
    };
    let (out, p, elapsed) = with_progress(o, |p| extract::extract(&req, p))?;
    finish(
        o,
        &p,
        out.output.as_path(),
        json!({
            "action": "extract",
            "source": src,
            "output": out.output,
            "format": out.format.name(),
            "entries": out.entries,
            "elapsed_ms": elapsed,
        }),
    );
    Ok(())
}

fn run_compress(o: &Opts) -> Result<(), Error> {
    let format = match &o.format {
        Some(f) => Some(Format::parse(f).ok_or_else(|| bad(format!("unknown format {f:?}")))?),
        None => None,
    };
    let req = CompressRequest {
        sources: o.paths.clone(),
        output: o.output.clone(),
        format,
        level: o.level,
        overwrite: o.overwrite,
        split: o.split,
    };
    let (out, p, elapsed) = with_progress(o, |p| compress::compress(&req, p))?;
    finish(
        o,
        &p,
        out.output.as_path(),
        json!({
            "action": "compress",
            "sources": o.paths,
            "output": out.output,
            "parts": absolute_all(&out.parts),
            "format": out.format.name(),
            "entries": out.entries,
            "bytes": out.bytes,
            "elapsed_ms": elapsed,
        }),
    );
    Ok(())
}

fn run_list(o: &Opts, src: &Path) -> Result<(), Error> {
    let limit = o.limit.unwrap_or(1000);
    let (l, p, _) = with_progress(o, |p| {
        list::list(src, o.password.as_deref(), Some(limit), p)
    })?;
    if o.json {
        let entries: Vec<Value> = l
            .entries
            .iter()
            .map(|e| json!({ "name": e.name, "size": e.size, "kind": e.kind.as_str() }))
            .collect();
        println!(
            "{}",
            json!({
                "ok": true,
                "action": "list",
                "source": src,
                "format": l.format.name(),
                "volumes": absolute_all(&l.volumes),
                "missing_volumes": l.missing,
                "total_entries": l.total_entries,
                "total_size": l.total_size,
                "truncated": l.truncated,
                "entries": entries,
                "warnings": p.warnings(),
            })
        );
        return Ok(());
    }
    let mut out = std::io::stdout().lock();
    for e in &l.entries {
        let size = e.size.map_or_else(|| "-".into(), human);
        let name = if e.kind == list::Kind::Dir && !e.name.ends_with('/') {
            format!("{}/", e.name)
        } else {
            e.name.clone()
        };
        let _ = writeln!(out, "{size:>10}  {name}");
    }
    let more = if l.truncated {
        format!(" (showing {}; use --limit)", l.entries.len())
    } else {
        String::new()
    };
    let _ = writeln!(
        out,
        "{} · {} entries · {}{more}",
        l.format.name(),
        l.total_entries,
        human(l.total_size)
    );
    if l.volumes.len() > 1 {
        let _ = writeln!(out, "{} volumes", l.volumes.len());
    }
    if !l.missing.is_empty() {
        let _ = writeln!(out, "missing volumes: {}", l.missing.join(", "));
    }
    warn_all(o, &p);
    Ok(())
}

fn run_doctor(o: &Opts) -> Result<(), Error> {
    let tools: Vec<Value> = TOOLS
        .iter()
        .map(|t| {
            let found = t.find();
            json!({
                "name": t.name,
                "found": found.is_some(),
                "binary": found,
                "purpose": t.purpose,
                "install_hint": t.install_hint(),
            })
        })
        .collect();
    if o.json {
        println!(
            "{}",
            json!({ "ok": true, "action": "doctor", "version": version(), "tools": tools })
        );
        return Ok(());
    }
    println!(
        "handy {} — built-in: zip, 7z, tar, gz, bz2, xz, zst",
        version()
    );
    for t in &tools {
        let mark = if t["found"] == true { "ok " } else { "-- " };
        println!(
            "{mark} {:<6} {}",
            t["name"].as_str().unwrap_or(""),
            t["purpose"].as_str().unwrap_or("")
        );
        if t["found"] != true {
            println!(
                "       install: {}",
                t["install_hint"].as_str().unwrap_or("")
            );
        }
    }
    Ok(())
}

/// Run `job` on this thread while a progress line renders on stderr (TTY only, not with
/// --json/-q). Ctrl-C cancels cleanly; a second Ctrl-C exits at once with 130.
fn with_progress<T>(
    o: &Opts,
    job: impl FnOnce(&Arc<Progress>) -> handy::Result<T>,
) -> Result<(T, Arc<Progress>, u64), Error> {
    let p = Progress::new();
    let cancel = p.clone();
    let pressed = AtomicBool::new(false);
    let _ = ctrlc::set_handler(move || {
        if pressed.swap(true, Ordering::SeqCst) {
            std::process::exit(130);
        }
        cancel.cancel();
    });
    let show = !o.json && !o.quiet && std::io::stderr().is_terminal();
    let start = Instant::now();
    let done = AtomicBool::new(false);
    let result = thread::scope(|s| {
        if show {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(100));
                    if !done.load(Ordering::Relaxed) {
                        eprint!("\r\x1b[2K{}", status_line(&p, start.elapsed()));
                    }
                }
                eprint!("\r\x1b[2K");
            });
        }
        let r = job(&p);
        done.store(true, Ordering::Relaxed);
        r
    });
    let elapsed = start.elapsed().as_millis() as u64;
    result.map(|t| (t, p, elapsed))
}

fn status_line(p: &Progress, elapsed: Duration) -> String {
    let (done, total) = p.snapshot();
    let secs = elapsed.as_secs_f64().max(0.001);
    let speed = done as f64 / secs;
    let mut line = if total > 0 && done <= total {
        let pct = done as f64 * 100.0 / total as f64;
        let eta = if speed > 0.0 {
            format!("  ETA {}", hms(((total - done) as f64 / speed) as u64))
        } else {
            String::new()
        };
        format!(
            "{pct:5.1}%  {}/{}  {}/s{eta}",
            human(done),
            human(total),
            human(speed as u64)
        )
    } else {
        format!("working… {}", hms(elapsed.as_secs()))
    };
    let item = p.item();
    if !item.is_empty() {
        line.push_str("  ");
        line.push_str(&item);
    }
    let width = std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(100usize);
    line.chars().take(width.saturating_sub(1)).collect()
}

fn finish(o: &Opts, p: &Progress, output: &Path, mut summary: Value) {
    let output = std::path::absolute(output).unwrap_or_else(|_| output.to_path_buf());
    summary["output"] = json!(output);
    if o.json {
        summary["ok"] = json!(true);
        summary["warnings"] = json!(p.warnings());
        println!("{summary}");
    } else {
        println!("{}", output.display());
        warn_all(o, p);
    }
}

fn absolute_all(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()))
        .collect()
}

fn warn_all(o: &Opts, p: &Progress) {
    if !o.quiet {
        for w in p.warnings() {
            eprintln!("handy: warning: {w}");
        }
    }
}

fn error_json(e: &Error) -> Value {
    json!({ "code": e.code.as_str(), "message": e.message, "detail": e.detail })
}

fn shell_quote(p: &Path) -> String {
    let s = p.display().to_string();
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
    {
        s
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}
