# Failure handling

handy's promise: **a failed or cancelled run leaves nothing behind, and says
exactly why it failed.**

## Error codes

Every failure is an `Error { code, message, detail }`. Codes are stable —
scripts and agents key off them.

| code | exit | typical cause |
| --- | --- | --- |
| `UNSUPPORTED_INPUT` | 1 | not an archive; writing RAR |
| `BAD_REQUEST` | 1 | bad flags, unknown format, missing/wrong password, missing volumes (`detail` lists them), a bare stream asked to hold a folder, a `--split` size under 64K |
| `MISSING_BINARY` | 1 | `.rar` without `unrar`/`7z`; `detail` has the install command |
| `NOT_FOUND` | 2 | source path doesn't exist |
| `PERMISSION_DENIED` | 2 | can't read/write; MCP path outside `--allow-roots` |
| `IO_ERROR` | 2 | corrupt/truncated archive, disk full, unsafe entry path, external tool failed (`detail` has its stderr) |
| `ABORTED` | 2 | Ctrl-C, SIGTERM, Esc in the TUI, or an MCP cancel |

Exit code 1 means "fix the request", 2 means "it failed while running".
With `--json` the CLI prints `{"ok": false, "error": {...}}`; the MCP server
returns the same object as an `isError` tool result.

## Nothing half-done

- **Extract (default mode)** stages everything in a hidden
  `.<archive>.handy-partial-*` directory next to the archive and moves the
  result into place only after the last entry is written. Any error or
  cancel deletes the staging directory.
- **Extract with `-o DIR`** writes straight into DIR, so an error can leave
  the entries written so far. Existing files are never replaced without
  `--overwrite`.
- **Compress** writes `.<output>.<random>.partial` in the output directory,
  fsyncs it, and renames it into place on success; on failure the temp file
  is deleted. The final name never overwrites unless `--overwrite`.
- A `SIGKILL` (or power loss) can't run cleanup; it may leave a hidden
  `.handy-partial-*` directory or `.partial` file. They are safe to delete.

## Cancellation

Cancel sets a flag the engine checks on every read and between entries. The
job then unwinds through the same cleanup as an error and reports `ABORTED`.
The CLI's first Ctrl-C cancels; a second one exits immediately with 130. The
TUI and MCP wait for the cleanup before reporting.

## Warnings (not failures)

Some things are skipped on purpose and reported in `warnings`:

- symlinks and hard links inside archives (handy only extracts files and folders);
- device, FIFO and socket files, both when extracting and when compressing;
- symlinks when writing 7z (zip and tar store them as links).

## Unsafe archives

An entry with an absolute path, a `..` component, or (on Windows) a drive
letter, alternate stream or device name aborts the whole extraction with
`IO_ERROR: unsafe entry path` — nothing is written outside the destination,
and in default mode nothing is written at all.

## Tests

`tests/extract.rs`, `tests/compress.rs`, `tests/external.rs` and
`tests/missing_binary.rs` cover truncated archives, traversal names, skipped
links, cancel-without-leftovers, wrong passwords, missing volumes and missing
tools; `tests/cli.rs` and `tests/mcp.rs` check the codes and JSON shapes end
to end.
