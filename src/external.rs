//! RAR and split 7z (`x.7z.001`) go through the system `unrar` / `7z`: no pure-Rust
//! decoder covers them. Arguments are fixed (no shell), stdin is closed so a password
//! prompt can't hang, and cancelling kills the child.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::format::Format;
use crate::{Code, Error, Progress, Result};

pub struct Tool {
    pub name: &'static str,
    /// Executable names tried in order.
    pub binaries: &'static [&'static str],
    pub purpose: &'static str,
}

pub const UNRAR: Tool = Tool {
    name: "unrar",
    binaries: &["unrar", "unrar-free"],
    purpose: "extract .rar archives (7z is used when unrar is missing)",
};

pub const SEVEN_ZIP: Tool = Tool {
    name: "7z",
    binaries: &["7z", "7zz", "7za"],
    purpose: "extract split .7z.001 sets, and .rar without unrar",
};

pub const TOOLS: [&Tool; 2] = [&UNRAR, &SEVEN_ZIP];

impl Tool {
    /// The first candidate that actually starts, if any.
    pub fn find(&self) -> Option<String> {
        candidates(self).into_iter().find(|bin| {
            Command::new(bin)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|mut c| {
                    let _ = c.kill();
                    let _ = c.wait();
                })
                .is_ok()
        })
    }

    pub fn install_hint(&self) -> &'static str {
        match (self.name, std::env::consts::OS) {
            ("unrar", "macos") => "brew install sevenzip   (7zz also extracts RAR)",
            ("unrar", "windows") => "install 7-Zip from https://7-zip.org or WinRAR",
            ("unrar", _) => "sudo apt install unrar   (dnf install unrar · pacman -S unrar)",
            (_, "macos") => "brew install sevenzip",
            (_, "windows") => "install 7-Zip from https://7-zip.org",
            _ => "sudo apt install 7zip   (dnf install p7zip · pacman -S 7zip)",
        }
    }
}

fn candidates(tool: &Tool) -> Vec<String> {
    let mut v: Vec<String> = tool.binaries.iter().map(|b| b.to_string()).collect();
    if cfg!(windows)
        && let Ok(pf) = std::env::var("ProgramFiles")
    {
        let extra = match tool.name {
            "unrar" => r"WinRAR\UnRAR.exe",
            _ => r"7-Zip\7z.exe",
        };
        v.push(format!(r"{pf}\{extra}"));
    }
    v
}

/// Extract `src` (a RAR or split 7z) into `root`. `fresh_root` means `root` is our own
/// staging dir, so any symlinks the tool created can be removed afterwards.
pub fn extract(
    src: &Path,
    format: Format,
    root: &Path,
    password: Option<&str>,
    overwrite: bool,
    fresh_root: bool,
    p: &Progress,
) -> Result<()> {
    let unrar = (format == Format::Rar).then(|| UNRAR.find()).flatten();
    let (bin, args) = if let Some(bin) = unrar {
        let mut a = vec![
            "x".to_string(),
            "-y".into(),
            if overwrite { "-o+" } else { "-o-" }.into(),
            password.map_or("-p-".into(), |pw| format!("-p{pw}")),
        ];
        a.push(src.display().to_string());
        a.push(format!("-op{}", root.display()));
        (bin, a)
    } else if let Some(bin) = SEVEN_ZIP.find() {
        let mut a = vec![
            "x".to_string(),
            "-y".into(),
            if overwrite { "-aoa" } else { "-aos" }.into(),
        ];
        if let Some(pw) = password {
            a.push(format!("-p{pw}"));
        }
        a.push(src.display().to_string());
        a.push(format!("-o{}", root.display()));
        (bin, a)
    } else {
        let tool = if format == Format::Rar {
            &UNRAR
        } else {
            &SEVEN_ZIP
        };
        return Err(Error::new(
            Code::MissingBinary,
            format!("{} needs {} on PATH", format.name(), tool.name),
        )
        .with_detail(tool.install_hint()));
    };

    p.set_item(&src.display().to_string());
    // ponytail: the password is on the child's argv (visible in `ps`) because unrar/7z
    // have no stdin password mode that works without a TTY.
    let child = Command::new(&bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::io(&bin, e))?;
    run(child, &bin, p)?;

    if fresh_root {
        let (files, links) = tidy(root);
        p.entries.store(files, std::sync::atomic::Ordering::Relaxed);
        if links > 0 {
            p.warn(format!(
                "removed {links} symbolic link(s) created by {bin}: handy only extracts files and folders"
            ));
        }
    }
    Ok(())
}

/// Wait for the child, killing it if the job is cancelled.
fn run(mut child: Child, bin: &str, p: &Progress) -> Result<()> {
    let mut stderr = child.stderr.take();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr.as_mut() {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let status = loop {
        if p.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new(Code::Aborted, "cancelled"));
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(Error::io(bin, e)),
        }
    };
    let err = reader.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&err);
    let tail: String = text
        .trim()
        .chars()
        .rev()
        .take(2000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let code = if text.to_ascii_lowercase().contains("password") {
        Code::BadRequest
    } else {
        Code::IoError
    };
    Err(Error::new(code, format!("{bin} failed ({status})")).with_detail(tail))
}

/// Count regular files under `dir` and delete symlinks: (files, links removed).
fn tidy(dir: &Path) -> (u64, u64) {
    let Ok(rd) = fs::read_dir(dir) else {
        return (0, 0);
    };
    let (mut files, mut links) = (0, 0);
    for e in rd.flatten() {
        let path = e.path();
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => {
                if fs::remove_file(&path).is_ok() {
                    links += 1;
                }
            }
            Ok(m) if m.is_dir() => {
                let (f, l) = tidy(&path);
                files += f;
                links += l;
            }
            Ok(m) if m.is_file() => files += 1,
            _ => {}
        }
    }
    (files, links)
}
