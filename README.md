<div align="center">

<img src="docs/brand/wrenly.svg" alt="Handy Tools logo" width="160" />

# Handy Tools

**One command to extract and compress archives — fast, on any format**
*`handy file.tar.xz` · `handy my-folder` · done*

[![CI](https://github.com/FurkanEdizkan/Handy-Tools/actions/workflows/ci.yml/badge.svg)](https://github.com/FurkanEdizkan/Handy-Tools/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Conventional Commits](https://img.shields.io/badge/conventional%20commits-1.0.0-orange.svg)](https://www.conventionalcommits.org/en/v1.0.0/)

</div>

---

**Personal Note:** I really don't like uploading stuff to random websites in order to convert file types, also I deal with a lot of multi part archived files, multi part renames and other stuff. So we (me and claude) decided to build something simple which can be used locally both as app and in terminal, so we protect our privacy and I don't have to remember all of the complex terminal commands for each file conversion type.

Hope it will be helpful for someone, open for any feedback or fix.

---

`handy` is a single binary that opens and creates archives without you
remembering `tar -xJf` vs `unzip -d` vs `7z x -o`. It works out the format
itself, never overwrites anything by default, and never leaves a
half-written archive behind. People use it from the terminal or its
built-in file browser; AI agents use it through its MCP server or the
bundled skill.

```sh
handy photos.tar.zst        # extract next to the archive → photos/
handy photos                # compress the folder → photos.tar.zst
handy x big.7z -o ~/data    # extract into a specific folder
handy c a.txt b/ -o out.zip # pack several things; the extension picks the format
handy c big -o big.7z --split 2G   # parts big.7z.001, .002, … (7-Zip compatible)
handy big.7z.001            # extract a split set from any of its parts
handy ls release.tar.xz     # look inside without extracting
handy                       # file browser: arrows, Enter extracts, space + c compresses
```

## Formats

| | extract | compress |
| --- | --- | --- |
| zip (Deflate, Deflate64, AES/ZipCrypto) | ✓ | ✓ |
| 7z (LZMA2, AES) | ✓ | ✓ |
| tar, tar.gz/tgz, tar.bz2, tar.xz, tar.zst | ✓ | ✓ |
| single-file .gz, .bz2, .xz, .zst | ✓ | ✓ |
| split sets of any of the above (`x.7z.001`, `x.zip.001`, `x.tar.zst.001`) | ✓ | ✓ `--split SIZE` |
| rar, multi-part rar | ✓ via `unrar` / `7z` | — |

Everything except RAR is built in (pure Rust, plus the C zstd library).
Split sets made by `7z -v` (or HJSplit-style `name.001`) extract without
7-Zip installed. `handy doctor` shows whether `unrar`/`7z` are installed and
how to get them.

With no `-o`, `handy c` picks what your OS opens natively: `.tar.zst` on
Linux, `.tar.gz` on macOS, `.zip` on Windows (a single file becomes a
bare `.zst`/`.gz` stream).

## Fast on big archives

- gzip, xz, zstd and 7z compress on every core; multi-block `.xz` files
  (what `xz -T0` and most downloads produce) also decompress in parallel.
- Everything streams with large buffers, so a 50 GB archive needs no
  more memory than a 50 MB one.
- A progress line shows percent, speed and ETA; Ctrl-C stops cleanly.

Measured numbers against the system tools: [docs/benchmarks/](docs/benchmarks/).

## Safe by default

- **Extract** goes into a fresh folder next to the archive (`photos/`,
  then `photos-1/` …); an archive with one top-level folder isn't nested
  twice. It is staged in a hidden temp dir and only moved into place
  when it succeeds.
- **Compress** writes a hidden `.partial` file and renames it on success,
  so a failed or cancelled run leaves nothing behind.
- Entries with absolute paths or `..` abort the extraction; symlinks and
  device files inside archives are skipped with a warning.
- No network calls, no telemetry, no config files.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/FurkanEdizkan/Handy-Tools/main/install.sh | sh
```

Linux and macOS (x86_64 and arm64). On **Windows**, download the `.zip`
from the [latest release](https://github.com/FurkanEdizkan/Handy-Tools/releases)
and put `handy.exe` on your PATH. From source: `cargo install --path . --locked`.
Details: [docs/INSTALL.md](docs/INSTALL.md).

## For AI agents

- **Skill:** the installer copies [skills/handy/SKILL.md](skills/handy/SKILL.md)
  to `~/.claude/skills/handy/` when Claude is set up; agents then call
  `handy x|c|ls … --json` and read one JSON result object.
- **MCP:** `claude mcp add -s user handy-tools -- "$(command -v handy)" mcp`
  exposes `archive_extract`, `archive_compress`, `archive_list` and `doctor`.

See [AGENTS.md](AGENTS.md) for the result format and error codes.

## Status

Pre-1.0, on calver pre-releases (`v{YYYY}.{M}.{D}-beta.{N}`). The Go
"Handy Tools" suite (image/PDF tools, desktop app, web UI) was retired in
favour of this archive-only tool; its history is in git.

## More

- [docs/CLI.md](docs/CLI.md) — every command, flag, and the JSON output
- [docs/INSTALL.md](docs/INSTALL.md) — installer flags, Windows, building from source
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — how the crate is laid out
- [docs/FAILURE_HANDLING.md](docs/FAILURE_HANDLING.md) — error codes, cleanup, cancellation
- [docs/RELEASES.md](docs/RELEASES.md) — calver and the release pipeline
- [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/PR_GUIDELINES.md](docs/PR_GUIDELINES.md)

Third-party libraries and their licenses are credited in [NOTICE](NOTICE).

## License

[MIT](LICENSE).
