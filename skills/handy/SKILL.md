---
name: handy
description: Extract, compress, or list archives with the `handy` CLI — one command for zip, 7z, tar, tar.gz/tgz, tar.bz2, tar.xz, tar.zst, .gz/.bz2/.xz/.zst, rar, and multi-part/split sets (x.7z.001, x.zip.001, part1.rar). Use it whenever you need to unzip, untar, unrar, decompress, unpack, join and extract parts, inspect, pack, zip up, compress, or split files or folders into parts, especially large ones; prefer it over hand-picking tar/unzip/7z/cat/split flags per format.
---

# handy

`handy` picks the format itself (by extension, then by content), never overwrites by
default, and leaves nothing behind when it fails. Always pass `--json`: stdout is then a
single JSON object, and progress never mixes into it.

## Extract

```sh
handy x ARCHIVE --json                 # fresh folder next to the archive
handy x ARCHIVE -o DIR --json          # straight into DIR (created if missing)
handy x ARCHIVE --password PW --json   # encrypted zip / 7z / rar
handy x big.7z.001 --json              # split set: pass any part; no 7z needed
```

- Default (no `-o`): a multi-entry archive becomes `<stem>/` beside it; an archive whose
  only top-level entry is `proj/` becomes `proj/` (no `proj/proj`). Taken names get
  `-1`, `-2`, ... Read the real path from `output`; don't guess it.
- With `-o DIR`, existing files make it fail unless you add `--overwrite`.
- Split sets (`x.7z.001`, `x.zip.001`, `x.tar.zst.001`, `name.001`, made by
  `7z -v` or `handy --split`) are read natively as one archive; don't `cat`
  the parts together first. A missing part fails with `BAD_REQUEST` naming it.
- Only files and folders are written. Symlinks and hard links in the archive are skipped
  and reported in `warnings`. Entries with absolute paths or `..` abort the extraction.

## Compress

```sh
handy c PATH... -o OUT.tar.zst --json  # format follows OUT's extension
handy c FOLDER --json                  # <folder>.tar.zst next to it (Linux; .tar.gz on macOS, .zip on Windows)
handy c FILE --json                    # FILE.zst (a single file becomes a bare stream)
handy c PATH -o OUT -l 9 --json        # 1 = fastest … 9 = smallest
handy c PATH -o OUT.zip --split 2G --json   # parts OUT.zip.001, .002, … (64K minimum)
```

- Output extensions: `.tar.zst` `.tar.gz` `.tar.xz` `.tar.bz2` `.tar` `.zip` `.7z`; for a
  single file also `.zst` `.gz` `.xz` `.bz2`. `-f FORMAT` overrides the extension.
- For big data use `.tar.zst`: multi-threaded and fast. Use `.zip` when the recipient is
  on Windows, `.tar.gz` for the widest compatibility.
- An existing output gets a free name (`out-1.tar.zst`) unless you pass `--overwrite`.
- `--split SIZE` cuts any format into numbered parts, listed in `parts` (`output` is
  the first). `K`/`M`/`G` are 1024-based (`100K` = 102400 bytes); for a hard decimal
  limit such as an email cap, pass plain bytes (`--split 100000`). Every part but the
  last is exactly SIZE.
- A single part can't be opened on its own. handy and 7-Zip open the set from
  `.001`; for Explorer/Finder/unzip, join them first: `cat OUT.zip.0* > OUT.zip`, or
  on Windows `copy /b OUT.zip.001+OUT.zip.002+OUT.zip.003 OUT.zip`.
- RAR can't be written.

## Inspect

```sh
handy ls ARCHIVE --json --limit 200    # format, entries[{name,size,kind}], total_entries, total_size, truncated, volumes, missing_volumes
handy doctor --json                    # are unrar / 7z installed? (only needed for .rar)
```

## Results and errors

Success (extract/compress): `{"ok": true, "action": ..., "output": "/abs/path", "format": ..., "entries": N, "warnings": [...]}`; compress adds `"parts": [...]` and `"bytes"`. Paths in results are absolute, except `source`/`sources`, which echo your arguments.

Failure: `{"ok": false, "error": {"code": ..., "message": ..., "detail": ...}}`. The exit
code is 1 when the request is wrong and 2 when the run failed:

| code | exit | what to do |
| --- | --- | --- |
| `UNSUPPORTED_INPUT` | 1 | not an archive, or a format handy can't write (RAR) |
| `BAD_REQUEST` | 1 | fix the arguments: missing password, wrong password, unknown format, missing parts/volumes listed in `detail`, split size under 64K |
| `MISSING_BINARY` | 1 | .rar needs unrar or 7z; `detail` has the install command |
| `NOT_FOUND` / `PERMISSION_DENIED` | 2 | check the path and permissions |
| `IO_ERROR` | 2 | corrupt or truncated archive, disk full, unsafe entry path |
| `ABORTED` | 2 | cancelled; nothing partial was left behind |

## Don'ts

- Don't run bare `handy` or `handy tui`: that opens an interactive file browser for people.
- Don't add `rm -rf` cleanup after a failure: handy already removed its temp files.
- If this machine registers the `handy-tools` MCP server, its tools (`archive_extract`,
  `archive_compress`, `archive_list`, `doctor`) do the same work and take the same options
  (`archive_compress` takes `split: "2G"`).
