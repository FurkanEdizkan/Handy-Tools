# Command reference

```
handy                         file browser (when stdin and stdout are a terminal)
handy <archive> [options]     extract (same as `handy x`)
handy <folder>  [options]     compress (same as `handy c`)
handy x|extract  <archive>    [-o DIR] [--password PW] [--overwrite]
handy c|compress <path>...    [-o FILE] [-f FORMAT] [-l 1-9] [--split SIZE] [--overwrite]
handy ls|list    <archive>    [--password PW] [--limit N]
handy doctor
handy tui [DIR]
handy mcp [--allow-roots DIR[,DIR...]]
handy version | help
```

Common options: `--json` (one JSON object on stdout), `-q/--quiet` (no
progress line or warnings). Options may come before or after paths.

## Extract

```sh
handy x photos.tar.zst           # → ./photos/ next to the archive
handy x release.zip -o build/    # into build/ (created if needed)
handy x secret.7z --password pw
handy x backup.7z.001            # split set (7z -v, handy --split): any part works
handy x set.part1.rar            # multi-part RAR: point at the first volume
```

- Without `-o`, a multi-entry archive becomes `<stem>/` beside it. If the
  archive holds a single top-level entry (`proj/`), that entry is placed
  directly (`proj/`, not `proj/proj/`). Existing names are never reused:
  `photos-1/`, `photos-2/` … The run is staged in a hidden
  `.<archive>.handy-partial-*` directory and moved into place only on success.
- With `-o DIR`, files land straight in DIR; an existing file fails the run
  unless `--overwrite` is given (folders merge).
- A bare stream (`notes.txt.gz`) becomes `notes.txt`.
- Formats are detected by extension, then by content.
- Split sets (`x.7z.001`, `x.zip.001`, `x.tar.zst.001`, `name.001`) are read
  natively, as one archive cut into pieces; 7-Zip doesn't need to be
  installed. Pass any part. Missing parts are reported before anything runs.

## Compress

```sh
handy c photos                       # → photos.tar.zst (Linux), .tar.gz (macOS), .zip (Windows)
handy c big.log                      # → big.log.zst (single file: bare stream)
handy c src docs -o release.tar.xz   # format from the extension
handy c data -o data.7z -l 9         # 1 = fastest, 9 = smallest
handy c data -f zip                  # → data.zip
handy c media -o media.zip --split 2G  # → media.zip.001, .002, … of 2 GiB each
```

Output formats: `tar.zst`, `tar.gz`, `tar.xz`, `tar.bz2`, `tar`, `zip`, `7z`,
and for a single file `zst`, `gz`, `xz`, `bz2`. `-f` overrides the extension.
An existing output gets a free name (`out-1.zip`) unless `--overwrite`.
Folders keep empty directories, permissions and modification times; symlinks
are stored as links (7z skips them); FIFOs and devices are skipped.

`--split SIZE` (`64K` minimum; `500M`, `2G`, `1T`; 1024-based like `7z -v`;
plain bytes such as `100000` for a decimal limit) cuts the archive into `FILE.001`, `FILE.002`, … Every part but the last is
exactly SIZE bytes. The parts are one archive cut into pieces, so handy,
7-Zip, PeaZip and WinRAR open the set from `.001`; tools that can't (Windows
Explorer, macOS Archive Utility, `unzip`) open the joined file:
`cat media.zip.0* > media.zip` (`copy /b media.zip.001+media.zip.002 media.zip`
on Windows). `--json` lists every part in `parts`; plain output prints the
first part. A taken name moves the whole set to `media-1.zip.001`, …;
`--overwrite` replaces the set and deletes leftover higher parts from an older one.

## List

```sh
handy ls release.tar.xz
handy ls big.zip --json --limit 50
```

Zip and 7z read their index instantly; tarballs are decompressed and scanned
(nothing is written). Split sets list like the archive they make up. Listing
RAR isn't supported.

## Doctor

Shows the version and whether `unrar` and `7z` are installed (needed only for
`.rar`), with an install command for your OS.

## Progress, cancellation, output

- On a terminal, stderr shows `percent  done/total  speed  ETA  entry`.
- Ctrl-C (or SIGTERM) cancels: staging dirs and `.partial` files are removed
  and the exit code is 2 (`ABORTED`). A second Ctrl-C quits immediately.
- Stdout carries only the result: the absolute output path, or with `--json`:

```json
{"ok":true,"action":"extract","source":"photos.tar.zst","output":"/home/me/photos","format":"tar.zst","entries":412,"elapsed_ms":930,"warnings":[]}
{"ok":false,"error":{"code":"NOT_FOUND","message":"nope.zip: No such file or directory (os error 2)","detail":null}}
```

Exit codes: 0 success; 1 the request was wrong (`UNSUPPORTED_INPUT`,
`BAD_REQUEST`, `MISSING_BINARY`); 2 it failed while running (`IO_ERROR`,
`PERMISSION_DENIED`, `NOT_FOUND`, `ABORTED`).

## File browser (TUI)

`handy` (or `handy tui DIR`): ↑/↓ or j/k move, Enter opens a folder or
extracts an archive, ← or Backspace goes up, space marks, `c` compresses the
marked items (or the selected one) — type a name, Tab cycles the format, ↓
moves to the split size (`2G` cuts the archive into `.001`, `.002`, … parts;
empty = one file) — `r` refreshes, `q` quits. During a job, Esc cancels.

## MCP

`handy mcp` serves the same operations over the Model Context Protocol on
stdio. See [AGENTS.md](../AGENTS.md).
