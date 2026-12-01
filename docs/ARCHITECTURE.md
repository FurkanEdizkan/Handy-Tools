# Architecture

One Rust crate, one binary. The library half holds the engine; `main.rs`, the
TUI and the MCP server are thin front ends over it.

```
src/
  lib.rs       Error + Code (stable codes, exit codes), Progress, CountingReader, human()/hms()
  format.rs    Format/Codec, detect() (extension → magic bytes → tar peek), naming, volumes
  codec.rs     the one codec map: decoder() for reading, Encoder for writing
  extract.rs   local_path(), entry loops for tar/zip/7z/streams, smart staging + finalize
  compress.rs  gather (sorted walk), tar/zip/7z/stream writers, .partial + persist
  list.rs      entry listing without extraction
  split.rs     numbered split sets: Joined (read parts as one stream), SplitWriter, parse_size
  external.rs  RAR through unrar/7z, doctor probes
  main.rs      CLI: routing, options, progress line, --json, Ctrl-C
  tui.rs       ratatui file browser
  mcp.rs       rmcp stdio server
tests/         integration tests (archives built at runtime), CLI/MCP/installer end to end
skills/handy/  the agent skill shipped in every release archive
```

## Engine contract

- Engine functions are synchronous: `extract(&ExtractRequest, &Arc<Progress>)`,
  `compress(&CompressRequest, &Arc<Progress>)`, `list(...)`. They return a
  typed outcome or an `Error { code, message, detail }`.
- `Progress` is a set of atomics (`done`, `total`, `entries`, current item,
  warnings, cancel flag). Front ends poll it — the CLI every 100 ms on stderr,
  the TUI every frame, MCP every 500 ms as progress notifications — so the
  engine never floods a channel with per-entry events.
- `CountingReader` wraps the compressed input: it counts bytes for progress
  and fails the next read once cancel is set. Cancellation surfaces as
  `ABORTED`, and the staging dir / `.partial` file is dropped on the way out.
- Front ends never touch archive formats. Adding a format means `format.rs`
  (detection, naming), `codec.rs` (if it is a stream codec) and the
  extract/compress/list entry loops.

## Codecs

| codec | read | write |
| --- | --- | --- |
| gzip | flate2 (zlib-rs), multi-member | gzp, parallel blocks |
| zstd | libzstd, 2 GiB window | libzstd, multithreaded |
| xz | lzma-rust2, parallel for multi-block files | lzma-rust2, multithreaded (blocks = 3× dictionary, threads capped by a 4 GiB memory budget) |
| bzip2 | libbz2-rs-sys (pure Rust), multi-stream | same, single-threaded |
| zip | zip (Deflate via zlib-rs, Deflate64, bzip2, zstd, AES) | zip, Deflate on every core (batches of entries merged in order; files ≥ 64 MiB stream on one); files that don't shrink are stored |
| 7z | sevenz-rust2 (LZMA/LZMA2/PPMd/BZip2/Deflate/zstd, AES) | sevenz-rust2, multithreaded LZMA2 (same blocks and memory budget as xz) |
| split sets (`x.7z.001`, any format) | `Joined` over the parts | `SplitWriter` (`--split`) |
| rar | system `unrar` / `7z` | — |

Everything is pure Rust except zstd, which binds the C library (statically
linked). The multithreaded xz reader holds whole blocks in memory, so it is
used only for files with more than one block; single-block files stream.

## Safety rules

- Entry names go through `local_path()`: absolute paths, any `..`, and on
  Windows drive letters, streams and device names abort the extraction.
- Only regular files and directories are written; links and special files
  are skipped and counted in a warning. With external tools, symlinks they
  create in the staging dir are deleted afterwards.
- Smart extraction stages in `.<archive>.handy-partial-*` next to the archive;
  compression writes `.<output>.<random>.partial` and renames with
  `persist_noclobber`, picking `-1`, `-2` names instead of overwriting.
- External tools run with fixed arguments, no shell, and stdin closed.

## Front ends

- **CLI** (`main.rs`): `handy <path>` routes to extract or compress by what the
  path is; explicit verbs otherwise. Stdout is only the result (path or one
  JSON object); everything else goes to stderr.
- **TUI** (`tui.rs`): one model with a mode enum (browse → name → running →
  done). Jobs run on a worker thread; Esc cancels and waits for cleanup.
- **MCP** (`mcp.rs`): current-thread tokio runtime; jobs run in
  `spawn_blocking`. Tool failures are `isError` results carrying the same
  error object as the CLI. `--allow-roots` checks resolved paths.

## Releases

GoReleaser's Rust builder cross-compiles with cargo-zigbuild for
linux (glibc 2.17) and macOS 11+ on x86_64 and arm64, and Windows x86_64. See
[RELEASES.md](RELEASES.md).
