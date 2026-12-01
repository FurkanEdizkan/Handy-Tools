//! `handy mcp`: the same engine over the Model Context Protocol (stdio).
//!
//! Tool failures come back as `isError` results carrying `{ok:false, error{code,...}}`,
//! never as protocol errors, so agents can read and act on them.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, Implementation, ProgressNotificationParam, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::compress::{CompressRequest, compress};
use crate::external::TOOLS;
use crate::extract::{ExtractRequest, extract};
use crate::format::Format;
use crate::list::list;
use crate::{Code, Error, Progress};

const DEFAULT_LIST_LIMIT: usize = 200;

pub fn run(allow_roots: Vec<PathBuf>) -> io::Result<()> {
    let roots = allow_roots
        .iter()
        .map(|r| std::fs::canonicalize(r).map(|c| fold_case(&c)))
        .collect::<io::Result<Vec<_>>>()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let service = Handy::new(roots)
            .serve(rmcp::transport::stdio())
            .await
            .map_err(io::Error::other)?;
        service.waiting().await.map_err(io::Error::other)?;
        Ok(())
    })
}

#[derive(Deserialize, JsonSchema)]
struct ExtractArgs {
    /// Archive to extract. Use an absolute path.
    source: String,
    /// Extract straight into this directory. Omit it to get a fresh folder next to the
    /// archive (or its single top-level entry); that never overwrites anything.
    destination: Option<String>,
    /// Password for an encrypted zip, 7z or rar.
    password: Option<String>,
    /// With `destination`: replace files that already exist there.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Deserialize, JsonSchema)]
struct CompressArgs {
    /// Files and/or folders to pack. Use absolute paths.
    sources: Vec<String>,
    /// Output file; its extension picks the format (.tar.zst, .tar.gz, .tar.xz, .zip, .7z,
    /// or .zst/.gz/.xz/.bz2 for a single file). Omit it for `<first source>.<OS default>`
    /// next to the first source.
    output: Option<String>,
    /// Force a format instead of using the extension: tar.zst, tar.gz, tar.xz, tar.bz2,
    /// tar, zip, 7z, zst, gz, xz, bz2.
    format: Option<String>,
    /// 1 = fastest … 9 = smallest. Omit for the codec default.
    level: Option<u32>,
    /// Replace an existing output instead of picking a free name like `x-1.tar.zst`.
    #[serde(default)]
    overwrite: bool,
    /// Cut the archive into parts of this size, e.g. "500M" or "2G" (1024-based, at
    /// least 64K). Parts are `<output>.001`, `.002`, ...; extract with the `.001` part.
    split: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct ListArgs {
    /// Archive to inspect. Use an absolute path.
    source: String,
    /// Password, only needed for 7z archives with encrypted headers.
    password: Option<String>,
    /// Maximum entries to return (default 200); `truncated` says if there were more.
    limit: Option<usize>,
}

#[derive(Clone)]
pub struct Handy {
    roots: Arc<Vec<PathBuf>>,
    #[expect(dead_code, reason = "read by the #[tool_handler] macro")]
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Handy {
    fn new(roots: Vec<PathBuf>) -> Self {
        Handy {
            roots: Arc::new(roots),
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        name = "archive_extract",
        description = "Extract any archive (zip, 7z, tar, tar.gz/bz2/xz/zst, .gz/.bz2/.xz/.zst; split sets such as x.7z.001 or x.zip.001 (pass any part); rar when unrar or 7z is installed). By default creates a fresh folder next to the archive and never overwrites; returns the path in `output`."
    )]
    async fn archive_extract(
        &self,
        Parameters(a): Parameters<ExtractArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let req = match (|| {
            Ok(ExtractRequest {
                source: self.check(&a.source)?,
                dest: a
                    .destination
                    .as_deref()
                    .map(|d| self.check(d))
                    .transpose()?,
                password: a.password,
                overwrite: a.overwrite,
            })
        })() {
            Ok(r) => r,
            Err(e) => return failure(&e, &[]),
        };
        let (r, p) = run_job(&ctx, move |p| extract(&req, p)).await;
        match r {
            Ok(o) => success(
                json!({
                    "output": o.output, "format": o.format.name(), "entries": o.entries,
                }),
                &p,
            ),
            Err(e) => failure(&e, &p.warnings()),
        }
    }

    #[tool(
        name = "archive_compress",
        description = "Compress files/folders into one archive, atomically (a failed run leaves nothing). The format follows `output`'s extension; prefer .tar.zst for large data (fast, multi-threaded). `split` (e.g. \"2G\") cuts it into numbered parts `<output>.001`, `.002`, ... listed in `parts`. Never overwrites unless `overwrite` is true; returns the path in `output`."
    )]
    async fn archive_compress(
        &self,
        Parameters(a): Parameters<CompressArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let req = match (|| {
            let format = a
                .format
                .as_deref()
                .map(|f| {
                    Format::parse(f).ok_or_else(|| {
                        Error::new(Code::BadRequest, format!("unknown format {f:?}"))
                    })
                })
                .transpose()?;
            if a.level.is_some_and(|l| !(1..=9).contains(&l)) {
                return Err(Error::new(Code::BadRequest, "level must be 1-9"));
            }
            let split = a
                .split
                .as_deref()
                .map(|s| {
                    crate::split::parse_size(s).ok_or_else(|| {
                        Error::new(Code::BadRequest, format!("can't read split size {s:?}"))
                            .with_detail("use e.g. 500M or 2G")
                    })
                })
                .transpose()?;
            Ok(CompressRequest {
                sources: a
                    .sources
                    .iter()
                    .map(|s| self.check(s))
                    .collect::<crate::Result<_>>()?,
                output: a.output.as_deref().map(|o| self.check(o)).transpose()?,
                format,
                level: a.level,
                overwrite: a.overwrite,
                split,
            })
        })() {
            Ok(r) => r,
            Err(e) => return failure(&e, &[]),
        };
        let (r, p) = run_job(&ctx, move |p| compress(&req, p)).await;
        match r {
            Ok(o) => success(
                json!({
                    "output": o.output, "parts": o.parts, "format": o.format.name(),
                    "entries": o.entries, "bytes": o.bytes,
                }),
                &p,
            ),
            Err(e) => failure(&e, &p.warnings()),
        }
    }

    #[tool(
        name = "archive_list",
        description = "List an archive's entries without extracting: format, volumes of multi-part sets (and any missing), entry names/sizes/kinds, totals. Zip and 7z are instant; tarballs are scanned."
    )]
    async fn archive_list(
        &self,
        Parameters(a): Parameters<ListArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let src = match self.check(&a.source) {
            Ok(s) => s,
            Err(e) => return failure(&e, &[]),
        };
        let limit = a.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        let pw = a.password;
        let (r, p) = run_job(&ctx, move |p| list(&src, pw.as_deref(), Some(limit), p)).await;
        match r {
            Ok(l) => {
                let entries: Vec<Value> = l
                    .entries
                    .iter()
                    .map(|e| json!({ "name": e.name, "size": e.size, "kind": e.kind.as_str() }))
                    .collect();
                success(
                    json!({
                        "format": l.format.name(), "volumes": l.volumes,
                        "missing_volumes": l.missing, "total_entries": l.total_entries,
                        "total_size": l.total_size, "truncated": l.truncated,
                        "entries": entries,
                    }),
                    &p,
                )
            }
            Err(e) => failure(&e, &p.warnings()),
        }
    }

    #[tool(
        name = "doctor",
        description = "Report the handy version and whether the optional unrar/7z tools (needed only for .rar) are installed, with install hints."
    )]
    async fn doctor(&self) -> CallToolResult {
        let tools: Vec<Value> = TOOLS
            .iter()
            .map(|t| {
                let found = t.find();
                json!({
                    "name": t.name, "found": found.is_some(), "binary": found,
                    "purpose": t.purpose, "install_hint": t.install_hint(),
                })
            })
            .collect();
        CallToolResult::structured(json!({
            "ok": true,
            "version": option_env!("HANDY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
            "built_in": ["zip", "7z", "tar", "gz", "bz2", "xz", "zst"],
            "tools": tools,
        }))
    }

    /// Resolve a client path (symlinks and `..` included) and enforce --allow-roots.
    fn check(&self, path: &str) -> crate::Result<PathBuf> {
        let p = Path::new(path);
        if self.roots.is_empty() {
            return Ok(p.to_path_buf());
        }
        let real = fold_case(&resolve(p));
        if self.roots.iter().any(|r| real.starts_with(r)) {
            Ok(p.to_path_buf())
        } else {
            Err(Error::new(
                Code::PermissionDenied,
                format!("{path} is outside the allowed roots"),
            ))
        }
    }
}

#[tool_handler]
impl ServerHandler for Handy {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "handy-tools",
                option_env!("HANDY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
            ))
            .with_instructions(
                "Extract, compress and list archives. Pass absolute paths. Every result has `ok`; \
                 on success `output` is the path that was created. Error codes: UNSUPPORTED_INPUT, \
                 BAD_REQUEST, MISSING_BINARY (fix the request) and IO_ERROR, PERMISSION_DENIED, \
                 NOT_FOUND, ABORTED (it failed while running).",
            )
    }
}

/// Run a blocking engine job, forwarding progress to the client and cancellation to the
/// job. Returns only after the job has finished its own cleanup.
async fn run_job<T: Send + 'static>(
    ctx: &RequestContext<RoleServer>,
    job: impl FnOnce(&Arc<Progress>) -> crate::Result<T> + Send + 'static,
) -> (crate::Result<T>, Arc<Progress>) {
    let p = Progress::new();
    let worker = p.clone();
    let mut handle = tokio::task::spawn_blocking(move || job(&worker));
    let token = ctx.meta.get_progress_token();
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            r = &mut handle => {
                let r = r.unwrap_or_else(|e| Err(Error::new(Code::IoError, format!("worker failed: {e}"))));
                return (r, p);
            }
            _ = ctx.ct.cancelled(), if !p.is_cancelled() => p.cancel(),
            _ = tick.tick() => {
                if let Some(t) = &token {
                    let (done, total) = p.snapshot();
                    let mut n = ProgressNotificationParam::new(t.clone(), done as f64);
                    if total > 0 {
                        n = n.with_total(total as f64);
                    }
                    let item = p.item();
                    if !item.is_empty() {
                        n = n.with_message(item);
                    }
                    let _ = ctx.peer.notify_progress(n).await;
                }
            }
        }
    }
}

fn success(mut v: Value, p: &Progress) -> CallToolResult {
    v["ok"] = json!(true);
    v["warnings"] = json!(p.warnings());
    CallToolResult::structured(v)
}

fn failure(e: &Error, warnings: &[String]) -> CallToolResult {
    CallToolResult::structured_error(json!({
        "ok": false,
        "error": { "code": e.code.as_str(), "message": e.message, "detail": e.detail },
        "warnings": warnings,
    }))
}

/// Absolute, `..`-free, symlink-resolved form of `p`, even if its tail doesn't exist yet
/// (an output path): canonicalize the deepest existing ancestor, re-append the rest.
fn resolve(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut clean = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            c => clean.push(c),
        }
    }
    let mut existing = clean.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return clean,
        }
    }
}

/// Windows paths compare case-insensitively.
fn fold_case(p: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().to_lowercase())
    } else {
        p.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_block_escapes() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("ok");
        std::fs::create_dir(&root).unwrap();
        // Same normalization as run().
        let h = Handy::new(vec![fold_case(&std::fs::canonicalize(&root).unwrap())]);
        assert!(h.check(root.join("a.zip").to_str().unwrap()).is_ok());
        assert!(
            h.check(root.join("new/out.tar.zst").to_str().unwrap())
                .is_ok()
        );
        let up = root.join("../secret.zip");
        assert_eq!(
            h.check(up.to_str().unwrap()).unwrap_err().code,
            Code::PermissionDenied
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.path(), root.join("link")).unwrap();
            let via_link = root.join("link/secret.zip");
            assert!(h.check(via_link.to_str().unwrap()).is_err());
        }
        assert!(Handy::new(vec![]).check("/anything").is_ok());
    }
}
