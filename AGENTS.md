# handy for AI agents

`handy` extracts, compresses and lists archives. Agents reach it two ways;
both run the same engine with the same rules.

- **Skill / CLI:** [skills/handy/SKILL.md](skills/handy/SKILL.md) (installed to
  `~/.claude/skills/handy/` by install.sh). Call `handy x|c|ls … --json` and read the
  single JSON object on stdout.
- **MCP:** `handy mcp` speaks MCP over stdio as server `handy-tools`.

## Wiring the MCP server

```sh
claude mcp add -s user handy-tools -- "$(command -v handy)" mcp
```

or in `~/.claude.json` / a project `.mcp.json`:

```json
{ "mcpServers": { "handy-tools": { "command": "/absolute/path/to/handy", "args": ["mcp"] } } }
```

`handy mcp --allow-roots /data,/home/me/work` confines every path (sources,
destinations, outputs) to those directories after resolving `..` and symlinks.
Without it, anything the local user can reach is allowed — the server is a
subprocess of your own client.

## Tools

| tool | arguments | returns |
| --- | --- | --- |
| `archive_extract` | `source`, `destination?`, `password?`, `overwrite?` | `output`, `format`, `entries` |
| `archive_compress` | `sources[]`, `output?`, `format?`, `level? (1-9)`, `overwrite?`, `split? ("2G")` | `output`, `parts[]`, `format`, `entries`, `bytes` |
| `archive_list` | `source`, `password?`, `limit? (200)` | `format`, `entries[{name,size,kind}]`, `total_entries`, `total_size`, `truncated`, `volumes`, `missing_volumes` |
| `doctor` | — | `version`, `built_in`, `tools[{name,found,install_hint}]` |

Pass absolute paths. Without `destination`, extraction creates a fresh folder
next to the archive (or lifts its single top-level entry) and never
overwrites; read the actual path from `output`. Without `output`, compression
writes `<first source>.<OS default>` next to the first source. With `split`
it writes numbered parts `<output>.001`, `.002`, … (`parts` lists them;
`output` is the first); extract or list a split set by passing any part. Long jobs send
progress notifications when the client provides a progress token, and a
client cancel stops the job after it has cleaned up.

## Results

Every result is JSON with `ok` and a `warnings` list (for example, links
skipped during extraction).

```json
{"ok": true, "output": "/home/me/photos", "format": "tar.zst", "entries": 412, "warnings": []}
{"ok": false, "error": {"code": "BAD_REQUEST", "message": "archive is encrypted: pass --password", "detail": null}}
```

Over MCP a failure is a tool result with `isError: true`, not a protocol error.
On the CLI the same object is printed with `--json`, and the exit code tells
the two kinds of failure apart:

| code | CLI exit | meaning |
| --- | --- | --- |
| `UNSUPPORTED_INPUT` | 1 | not an archive, or a format handy can't write (RAR) |
| `BAD_REQUEST` | 1 | wrong arguments, missing/wrong password, missing volumes (listed in `detail`) |
| `MISSING_BINARY` | 1 | .rar needs `unrar` (or `7z`); `detail` has the install command |
| `NOT_FOUND` | 2 | a path doesn't exist |
| `PERMISSION_DENIED` | 2 | not readable/writable, or outside `--allow-roots` |
| `IO_ERROR` | 2 | corrupt or truncated archive, disk full, unsafe entry path |
| `ABORTED` | 2 | cancelled; no partial output was left |

## Behaviour to rely on

- Format detection: extension first, then content (an extensionless tarball works).
- Extraction writes only files and folders; absolute or `..` entry names abort it.
- Compression is atomic: on any failure there is no output file.
- Existing outputs get a free name (`x-1.tar.zst`) unless `overwrite` is set.
- Never start the TUI (bare `handy` / `handy tui`) from an agent: it is interactive.

## Changes from the Go `htools-mcp`

The binary is now `handy mcp`; re-register the server (install.sh prints the
command). `archive_inspect` and `archive_pack_inspect` became `archive_list`.
The image, PDF, hash, diff and rename tools are gone. CLI `--json` prints one
final object instead of a stream of progress events.
