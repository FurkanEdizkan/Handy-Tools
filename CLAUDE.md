# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project shape

Handy Tools is one Rust crate that builds one binary, `handy`: extract, compress and list archives with a single command, fast on large files. It has four front ends over one engine:

- **CLI** (`src/main.rs`) — `handy <archive>` extracts, `handy <folder>` compresses, verbs `x|extract`, `c|compress`, `ls|list`, `doctor`, `tui`, `mcp`, `version`, `help`. Parsed with `lexopt`; stdout carries only the result (absolute path, or one object with `--json`).
- **TUI** (`src/tui.rs`) — ratatui file browser. Bare `handy` opens it only when stdin **and** stdout are terminals, so agents/scripts get help instead of a hung screen.
- **MCP** (`src/mcp.rs`) — `handy mcp`, rmcp over stdio, server `handy-tools`, tools `archive_extract`, `archive_compress`, `archive_list`, `doctor`. Optional `--allow-roots` confines resolved paths.
- **Agent skill** (`skills/handy/SKILL.md`) — shipped in every release archive; install.sh copies it to `~/.claude/skills/handy/`.

The engine (library half, `src/lib.rs` + modules) is the **only** place that knows about formats, touches archive files, or runs external binaries. `main.rs`, `tui.rs` and `mcp.rs` parse input and present results — never put format logic in them. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

Engine modules:

- `lib.rs` — `Error { code, message, detail }` with stable `Code`s and `exit_code()` (1 = bad request: `UNSUPPORTED_INPUT`, `BAD_REQUEST`, `MISSING_BINARY`; 2 = failed while running: `IO_ERROR`, `PERMISSION_DENIED`, `NOT_FOUND`, `ABORTED`), `Progress` (atomics the UIs poll + cancel flag + warnings), `CountingReader` (counts compressed bytes, fails reads after cancel with a non-`Interrupted` error).
- `format.rs` — `Format`/`Codec`, `detect()` (extension → magic bytes → peek 512 decoded bytes for "ustar"), `from_ext()`, `default_format()` (Linux tar.zst / macOS tar.gz / Windows zip; single file → bare stream), `split_ext()`/`candidates()`/`unique_path()` (compound-extension aware `-1`, `-2` naming), `volumes()` (multi-part RAR/7z with gap detection).
- `codec.rs` — the single codec map: `decoder()` (also used for the cheap peek, so it must stay single-threaded) and `Encoder` (gzp parallel gzip, multithreaded zstd/xz, bzip2). `lzma_mt()` sizes the 7z/xz encoders: blocks of 3× the dictionary, threads capped by a 4 GiB budget (unbounded, `-l 9` on many cores wanted ~30 GB).
- `extract.rs` — `local_path()` validates every entry name; own entry loops for tar/zip/7z/streams (never the crates' `unpack`/`extract`, which rewrite unsafe paths and create symlinks); smart mode stages in `.<archive>.handy-partial-*` and lifts a single top-level entry or renames to `<stem>`.
- `compress.rs` — sorted walk, writers, `.partial` temp file + `persist_noclobber` over free-name candidates (or `persist` with `--overwrite`). Zip is parallel: workers zip runs of entries into in-memory zips that `merge_archive` appends in walk order (one `ZipWriter` per batch on purpose: `ZipFileBuilder`'s fresh deflate state per file fragments glibc's heap into hundreds of MB); files ≥ 1 MiB whose first MiB doesn't deflate are stored.
- `split.rs` — numbered split sets (`x.7z.001`, `x.zip.001`, any format): `Joined` reads the parts as one Read+Seek stream (`extract::counted` always goes through it, so one file is a one-part set), `SplitWriter` writes `--split` parts as `.partial` temps that `compress::persist_parts` renames to `<out>.001…` (skipping bases with stale higher parts; `--overwrite` deletes them). Both keep only one part open. `format::split_part` decides what counts as a part: 3 digits, or more after a known archive extension.
- `list.rs` — listing without extraction. `external.rs` — RAR only, through `unrar`/`7z` (fixed args, no shell, stdin closed, symlinks removed from staging), and the doctor probes.

[AGENTS.md](AGENTS.md) is the canonical reference for agents (MCP tools, JSON results, error codes) and [skills/handy/SKILL.md](skills/handy/SKILL.md) the skill — update both when CLI flags, JSON output, error codes or MCP tools change.

## Common commands

```sh
cargo build --release               # target/release/handy
cargo test                          # unit + integration tests (tests/), incl. CLI, MCP and install.sh end to end
cargo test --test extract name      # one integration test file / filter
cargo fmt --check && cargo clippy --all-targets -- -D warnings
cargo deny check                    # licenses/advisories/bans/sources (cargo install cargo-deny)
cargo run -- help                   # CLI usage
cargo run -- mcp                    # MCP server on stdio
scripts/bench.sh [go-htools]        # hyperfine vs the Go build and system tools (downloads the kernel tree)
```

The toolchain is pinned in `rust-toolchain.toml` (1.100; sevenz-rust2 needs ≥ 1.93). Tests that need `7z`/`unrar` skip when the binary is missing; `tests/missing_binary.rs` empties PATH and so lives in its own test binary. `tests/large.rs` (over-4 GiB round trips, ~15 GiB of disk under `target/tmp`) is `#[ignore]`d: run it with `cargo test --release --test large -- --ignored` when touching zip64, split or streaming code.

## Rules worth knowing

- Every dependency is pure Rust except zstd (C libzstd via zstd-sys). Keep it that way: e.g. gzp's `any_zlib` feature pulls C zlib, so it stays off. flate2 needs `zlib-rs` + `runtime_detection` for SIMD.
- The multithreaded xz reader buffers whole blocks in RAM: use it only when `block_count() > 1`; single-block files stream.
- Extraction writes only files and directories; links/devices are skipped and reported once via `Progress::warn`.
- Nothing half-done: smart extract and compress are atomic; on error or cancel the staging dir / `.partial` file is dropped. Engine entry points map any error to `ABORTED` when the cancel flag is set (codecs wrap our cancel error).
- `ctrlc` is installed only by the CLI for extract/compress; the TUI and MCP cancel through `Progress::cancel`.
- New dependency → credit it in [NOTICE](NOTICE) and make sure `cargo deny check` accepts its license.
- Tests build archives at runtime (`tests/common/mod.rs`); don't commit binary fixtures.

## Installer script

[install.sh](install.sh) (POSIX sh, Linux/macOS) downloads `handy-tools_${VERSION}_${OS}_${ARCH}.tar.gz` from the newest GitHub release, verifies `checksums.txt`, installs `handy`, copies the skill when `${CLAUDE_CONFIG_DIR:-~/.claude}` exists (or `--with-skill`), removes legacy Go binaries (`htools htoolsd htools-mcp htools-gui`), prints the MCP re-register command if a Claude config still mentions `htools-mcp`, and lists `unrar`/`7z` if missing (`pkg_for` is its own source of truth for package names). Uninstall confirms on the terminal (never stdin) unless `--yes`, and only deletes files it owns. `tests/install.rs` covers it offline.

The asset name template must match `archives.name_template` + `project_name` in [.goreleaser.yaml](.goreleaser.yaml).

## Versioning & releases

Calver pre-releases while pre-1.0: every CI-green commit on `main` gets tagged `v{YYYY}.{M}.{D}-beta.{N}` and published as a GitHub pre-release. No manual version bump; don't tag manually.

`Cargo.toml` carries the placeholder `0.0.0-dev`; release builds get the calver version through `HANDY_VERSION` (set in `.goreleaser.yaml`, read with `option_env!` in `src/main.rs`).

1. CI runs (lint, tests on 3 OSes, cargo-deny, cross-build).
2. On success, [auto-tag.yml](.github/workflows/auto-tag.yml) (`workflow_run`) computes the next tag, pushes it, and calls [release.yml](.github/workflows/release.yml) via `workflow_call` (tags pushed with `GITHUB_TOKEN` don't trigger other workflows).
3. GoReleaser's **Rust builder** (needs ≥ v2.15) cross-compiles with cargo-zigbuild + zig for `x86_64/aarch64-unknown-linux-gnu.2.17`, `x86_64/aarch64-apple-darwin` (MACOSX_DEPLOYMENT_TARGET=11.0), `x86_64-pc-windows-gnu` (no Windows arm64: zig lacks libunwind for gnullvm; ARM Windows emulates x64); archives carry LICENSE, NOTICE, README and the skill (Windows: zip).
4. release.yml calls [verify-install.yml](.github/workflows/verify-install.yml), which runs `install.sh` on Ubuntu 22.04/24.04 and macOS 14 and checks `handy --version`, the skill, and a compress/extract round trip.

Release notes group `type!:` → Breaking changes, `feat:` → Changes, `fix:` → Fixes, the rest → Other; `docs/test/chore/ci` are filtered.

**Installer gotcha:** every calver build is a GitHub pre-release, and `/releases/latest` skips pre-releases, so install.sh lists `/releases?per_page=10` and picks the newest non-draft. Don't "simplify" that before v1.0.0.

## CI jobs

[ci.yml](.github/workflows/ci.yml) runs on every push/PR to `main` and `test` with no path filter (required checks must report on docs-only PRs). Keep the workflow name `CI` — auto-tag and promote-to-main key off it.

- `Lint (Rust)` — rustfmt, clippy `-D warnings`, shellcheck install.sh.
- `Test (ubuntu-latest | macos-latest | windows-latest)` — `cargo test --locked` (Linux installs p7zip).
- `Deny` — cargo-deny licenses/advisories/bans/sources against `deny.toml`.
- `Build` — `goreleaser build --snapshot` for all five targets.

These display names are the required status checks in the "Protect main and test" ruleset; renaming a job means updating the ruleset and [docs/PR_GUIDELINES.md](docs/PR_GUIDELINES.md).

## Branching & PR workflow

- **Never open PRs against `main`.** All contributor PRs target `test`; a scheduled workflow promotes `test` → `main` when CI is green.
- Branch prefixes: `feat/`, `fix/`, `docs/`, `refactor/`, `chore/`, `ci/`, `test/`.
- PR titles **must** be Conventional Commits (commitlint workflow). Scopes: `engine`, `cli`, `tui`, `mcp`, `skill`, `install`, `ci`, `release`, `deps`, `docs`.
- PRs merge with **merge commits**, never squash; keep every commit on the branch clean and Conventional too — they land in history and feed the changelog.

Full checklist in [docs/PR_GUIDELINES.md](docs/PR_GUIDELINES.md).

## Branding

Display brand **Handy Tools**, binary `handy`, MCP server name `handy-tools`. The vector mark is [docs/brand/wrenly.svg](docs/brand/wrenly.svg).
