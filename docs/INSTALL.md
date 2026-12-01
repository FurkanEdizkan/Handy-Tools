# Install

## Linux and macOS

```sh
curl -fsSL https://raw.githubusercontent.com/FurkanEdizkan/Handy-Tools/main/install.sh | sh
```

The installer picks the archive for your OS/arch (x86_64 or arm64) from the
newest release, verifies it against `checksums.txt`, and installs `handy` to
`~/.local/bin`. It also:

- copies the agent skill to `${CLAUDE_CONFIG_DIR:-~/.claude}/skills/handy/SKILL.md`
  if that Claude directory exists (force with `--with-skill`, skip with `--no-skill`);
- removes binaries left by the old Go suite (`htools`, `htoolsd`, `htools-mcp`,
  `htools-gui`) and prints the command to re-point an MCP client that still
  runs `htools-mcp`;
- lists `unrar` / `7z` if they're missing — only `.rar` and split `.7z.001`
  need them.

| flag | env | meaning |
| --- | --- | --- |
| `--version V` | `HANDY_TOOLS_VERSION` | install a specific release |
| `--dir PATH` | `HANDY_TOOLS_INSTALL_DIR` | install somewhere other than `~/.local/bin` |
| `--install-deps` | `HANDY_TOOLS_INSTALL_DEPS=1` | also install unrar/7z with apt, dnf, pacman or brew |
| `--with-skill` / `--no-skill` | `HANDY_TOOLS_WITH_SKILL=1` / `HANDY_TOOLS_NO_SKILL=1` | force / skip the agent skill |
| `--uninstall` | `HANDY_TOOLS_UNINSTALL=1` | remove handy, the legacy binaries, the skill, and the old config/cache |
| `--yes` | | don't ask before uninstalling or installing deps |
| `--no-color` | `NO_COLOR=1` | plain output |

Uninstall prints what it will remove and asks on the terminal first. It only
deletes files it put down: never archives you created or extracted.

Linux binaries need glibc 2.17 or newer (any distro from the last decade);
Alpine/musl isn't supported by the prebuilt binary — build from source there.

## Windows

Download `handy-tools_<version>_windows_amd64.zip` from the
[latest release](https://github.com/FurkanEdizkan/Handy-Tools/releases),
extract it, and put `handy.exe` somewhere on your PATH (Windows on ARM runs it
under x64 emulation). Windows may warn that
the binary is unsigned. For `.rar` and split `.7z.001`, install
[7-Zip](https://7-zip.org); handy finds it in `C:\Program Files\7-Zip` even if
it isn't on PATH. Copy `skills\handy\SKILL.md` from the zip to
`%USERPROFILE%\.claude\skills\handy\` to give Claude the skill.

## From source

Needs the Rust toolchain (rustup installs the pinned version from
`rust-toolchain.toml` automatically) and a C compiler for zstd.

```sh
git clone https://github.com/FurkanEdizkan/Handy-Tools && cd Handy-Tools
cargo install --path . --locked     # → ~/.cargo/bin/handy
```

## Optional tools

| tool | used for | install |
| --- | --- | --- |
| `unrar` | `.rar` | `apt install unrar` · `dnf install unrar` · `pacman -S unrar` |
| `7z` / `7zz` | split `.7z.001`, and `.rar` without unrar | `apt install 7zip` · `pacman -S 7zip` · `brew install sevenzip` |

`handy doctor` shows what's installed.
