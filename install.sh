#!/usr/bin/env sh
# Handy Tools installer — downloads the latest (or pinned) release from GitHub,
# verifies the checksum, puts the single `handy` binary into an install dir,
# installs the Claude agent skill when Claude is set up, and lists the optional
# system tools (unrar, 7z) for the few formats that need them.
#
#   curl -fsSL https://raw.githubusercontent.com/FurkanEdizkan/Handy-Tools/main/install.sh | sh
#
# Symmetric uninstall path:
#   curl -fsSL https://raw.githubusercontent.com/FurkanEdizkan/Handy-Tools/main/install.sh | sh -s -- --uninstall
#
# Knobs (env or flag):
#   HANDY_TOOLS_VERSION=2026.11.30-beta.1  # pin a specific version (default: latest)
#   HANDY_TOOLS_INSTALL_DIR=$HOME/...      # where to put handy (default: $HOME/.local/bin)
#   HANDY_TOOLS_INSTALL_DEPS=1             # also install unrar/7z (apt/dnf/pacman/brew)
#   HANDY_TOOLS_WITH_SKILL=1               # install the agent skill even if ~/.claude doesn't exist yet
#   HANDY_TOOLS_NO_SKILL=1                 # never install the agent skill
#   HANDY_TOOLS_UNINSTALL=1                # remove handy (+ legacy binaries, skill, old config) and exit
#   NO_COLOR=1                             # disable ANSI colors
#   --version V / --dir PATH / --install-deps / --with-skill / --no-skill / --uninstall / --yes / --no-color / --help
#
# This script is POSIX sh for Linux and macOS. On Windows, download the .zip
# from the release page and put handy.exe on your PATH.

set -eu

REPO="FurkanEdizkan/Handy-Tools"
PROJECT_NAME="handy-tools"
DEFAULT_INSTALL_DIR="${HOME}/.local/bin"
# Binaries the Go releases installed next to handy; removed on upgrade/uninstall.
LEGACY_BINS="htools htoolsd htools-mcp htools-gui"

VERSION="${HANDY_TOOLS_VERSION:-}"
INSTALL_DIR="${HANDY_TOOLS_INSTALL_DIR:-}"
INSTALL_DEPS="${HANDY_TOOLS_INSTALL_DEPS:-0}"
WITH_SKILL="${HANDY_TOOLS_WITH_SKILL:-0}"
NO_SKILL="${HANDY_TOOLS_NO_SKILL:-0}"
UNINSTALL="${HANDY_TOOLS_UNINSTALL:-0}"
ASSUME_YES=0
USE_COLOR=1

# ---- color helpers --------------------------------------------------------
if [ -n "${NO_COLOR:-}" ] || [ ! -t 1 ] || [ "${TERM:-dumb}" = "dumb" ]; then
  USE_COLOR=0
fi

color() {
  # $1 = ansi code, $2... = text
  code=$1; shift
  if [ "$USE_COLOR" = "1" ]; then
    printf '\033[%sm%s\033[0m' "$code" "$*"
  else
    printf '%s' "$*"
  fi
}
orange() { color '38;5;208' "$*"; }
amber()  { color '38;5;214' "$*"; }
dim()    { color '2'        "$*"; }
bold()   { color '1'        "$*"; }
green()  { color '32'       "$*"; }
red()    { color '31'       "$*"; }

# ---- banner ---------------------------------------------------------------
banner() {
  if [ "$USE_COLOR" = "1" ]; then
    printf '\n%s  %s\n  %s\n\n' \
      "$(bold "$(orange 'Handy Tools')")" \
      "$(dim 'one-line installer')" \
      "$(dim "$REPO")"
  else
    printf '\nHandy Tools — one-line installer\n  %s\n\n' "$REPO"
  fi
}

usage() {
  banner
  cat <<'EOF'
Installs `handy`: one command to extract and compress archives, with a file
browser (bare `handy`), an MCP server (`handy mcp`) and an agent skill.

  curl -fsSL https://raw.githubusercontent.com/FurkanEdizkan/Handy-Tools/main/install.sh | sh
  curl -fsSL https://raw.githubusercontent.com/FurkanEdizkan/Handy-Tools/main/install.sh | sh -s -- --uninstall

Knobs (env or flag):
  HANDY_TOOLS_VERSION=V              # pin a specific version (default: latest)
  HANDY_TOOLS_INSTALL_DIR=$HOME/...  # where to put handy (default: $HOME/.local/bin)
  HANDY_TOOLS_INSTALL_DEPS=1         # also install unrar/7z (apt/dnf/pacman/brew)
  HANDY_TOOLS_WITH_SKILL=1           # install the agent skill even without ~/.claude
  HANDY_TOOLS_NO_SKILL=1             # never install the agent skill
  HANDY_TOOLS_UNINSTALL=1            # remove everything this installer put down, then exit
  NO_COLOR=1                         # disable ANSI colors
  --version V / --dir PATH / --install-deps / --with-skill / --no-skill / --uninstall / --yes / --no-color / --help

The agent skill goes to ${CLAUDE_CONFIG_DIR:-~/.claude}/skills/handy/SKILL.md
when that Claude directory already exists (or with --with-skill).

Uninstall removes handy and the legacy htools, htoolsd, htools-mcp, htools-gui
binaries from the install dir, the agent skill file, and the old Go-era config
(the $HANDY_TOOLS_CONFIG file itself if set — never its directory — otherwise
$XDG_CONFIG_HOME/handy-tools or ~/.config/handy-tools) and cache dir. Archives
you created or extracted are never touched. Prompts on the terminal before
deleting unless --yes is set.

Targets Linux and macOS. On Windows, download the .zip from the release page.
EOF
  exit 0
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION="$2"; shift 2 ;;
    --version=*) VERSION="${1#--version=}"; shift ;;
    --dir) INSTALL_DIR="$2"; shift 2 ;;
    --dir=*) INSTALL_DIR="${1#--dir=}"; shift ;;
    --install-deps) INSTALL_DEPS=1; shift ;;
    --with-skill) WITH_SKILL=1; shift ;;
    --no-skill) NO_SKILL=1; shift ;;
    --no-gui) shift ;; # accepted for old automation; there is no GUI anymore
    --uninstall) UNINSTALL=1; shift ;;
    --yes|-y) ASSUME_YES=1; shift ;;
    --no-color) USE_COLOR=0; shift ;;
    --help|-h) usage ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

INSTALL_DIR="${INSTALL_DIR:-$DEFAULT_INSTALL_DIR}"
CLAUDE_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
SKILL_FILE="$CLAUDE_DIR/skills/handy/SKILL.md"

log()  { printf '%s %s\n' "$(orange '==>')" "$*"; }
warn() { printf '%s %s\n' "$(amber 'warn:')" "$*" >&2; }
die()  { printf '%s %s\n' "$(red 'error:')" "$*" >&2; exit 1; }
ok()   { printf '%s %s\n' "$(green ' ok ')" "$*"; }

# resolve_config_path prints the Go-era config location, using the lookup the
# old internal/config/config.go Path() used:
#   1. $HANDY_TOOLS_CONFIG itself if set. Only that file: it can live anywhere
#      (~/dotfiles/handy.yaml, even $HOME/handy.yaml), so its directory is
#      never ours to delete.
#   2. $XDG_CONFIG_HOME/handy-tools if set
#   3. $HOME/.config/handy-tools
resolve_config_path() {
  if [ -n "${HANDY_TOOLS_CONFIG:-}" ]; then
    printf '%s' "$HANDY_TOOLS_CONFIG"
  elif [ -n "${XDG_CONFIG_HOME:-}" ]; then
    printf '%s/handy-tools' "$XDG_CONFIG_HOME"
  else
    printf '%s/.config/handy-tools' "$HOME"
  fi
}

resolve_cache_dir() {
  if [ -n "${XDG_CACHE_HOME:-}" ]; then
    printf '%s/handy-tools' "$XDG_CACHE_HOME"
  else
    printf '%s/.cache/handy-tools' "$HOME"
  fi
}

# remove_owned deletes a config/cache path only if it is unmistakably ours: a
# regular file (the $HANDY_TOOLS_CONFIG case) or a directory named
# "handy-tools". Anything else is reported and left alone. Returns 0 when
# something was removed.
remove_owned() {
  if [ -f "$1" ] && [ ! -L "$1" ]; then
    rm -f "$1" && ok "removed $1"
  elif [ -d "$1" ] && [ ! -L "$1" ] && [ "$(basename "$1")" = "handy-tools" ]; then
    rm -rf "$1" && ok "removed $1"
  else
    warn "left $1 in place (not a handy-tools file or directory)"
    return 1
  fi
}

# confirm prints a [y/N] prompt and succeeds only on an explicit yes. The
# answer is read from the terminal, not stdin: under the documented
# `curl … | sh -s -- --uninstall`, stdin is the script itself. With no
# terminal at all the answer is "no" — pass --yes to run unattended.
confirm() {
  printf '%s ' "$(amber "$1")"
  reply=""
  if [ -t 0 ]; then
    read -r reply || reply=""
  elif (exec </dev/tty) 2>/dev/null; then
    read -r reply </dev/tty || reply=""
  else
    printf '\n'
    warn "no terminal to confirm on; re-run with --yes to proceed unattended"
  fi
  case "$reply" in
    y|Y|yes|YES) return 0 ;;
  esac
  return 1
}

plan_line() {
  # $1 = path; "remove" if present, "skip" otherwise
  if [ -e "$1" ]; then
    printf '  %s remove %s\n' "$(dim '-')" "$1"
  else
    printf '  %s skip   %s %s\n' "$(dim '-')" "$1" "$(dim '(not present)')"
  fi
}

# do_uninstall removes what this installer (or the Go-era one) put down, then
# exits. It runs before any network access.
do_uninstall() {
  cfg_path=$(resolve_config_path)
  cache_dir=$(resolve_cache_dir)
  bins="$INSTALL_DIR/handy"
  for b in $LEGACY_BINS; do bins="$bins $INSTALL_DIR/$b"; done

  log "uninstall plan"
  for p in $bins "$SKILL_FILE" "$cfg_path" "$cache_dir"; do plan_line "$p"; done

  if [ "$ASSUME_YES" != "1" ]; then
    confirm 'Proceed? [y/N]' || die "aborted"
  fi

  removed=0
  for b in $bins; do
    if [ -e "$b" ]; then
      rm -f "$b" && { ok "removed $b"; removed=$((removed+1)); }
    fi
  done
  if [ -f "$SKILL_FILE" ]; then
    rm -f "$SKILL_FILE" && { ok "removed $SKILL_FILE"; removed=$((removed+1)); }
    rmdir "$(dirname "$SKILL_FILE")" 2>/dev/null || true
  fi
  for p in "$cfg_path" "$cache_dir"; do
    if [ -e "$p" ]; then
      remove_owned "$p" && removed=$((removed+1))
    fi
  done
  log "done. removed $removed path(s)."
}

banner

if [ "$UNINSTALL" = "1" ]; then
  do_uninstall
  exit 0
fi

require() {
  command -v "$1" >/dev/null 2>&1 || die "missing required tool: $1"
}

require uname
require tar
# curl OR wget will work for downloads; we pick whichever is present.
if command -v curl >/dev/null 2>&1; then
  DL='curl -fsSL'
  DLO='curl -fsSL -o'
elif command -v wget >/dev/null 2>&1; then
  DL='wget -qO-'
  DLO='wget -qO'
else
  die "neither curl nor wget is installed"
fi

# api_get URL — fetch a GitHub API URL and print its body to stdout. Unlike a
# bare `curl -f`, it inspects the HTTP status so the failure message names what
# actually went wrong: 404 (no release published, or the repo slug is wrong)
# versus 403 (API rate limited). Requires $tmp to exist. Dies on any non-2xx.
api_get() {
  _url=$1
  _body="$tmp/api_body"
  if [ "${DL%% *}" = "curl" ]; then
    # -f is deliberately omitted here: with -f, curl exits 22 on a 4xx and
    # discards both the body and the status code — that is the exact ambiguity
    # this function exists to remove. -w prints the numeric status instead.
    _code=$(curl -sSL -o "$_body" -w '%{http_code}' "$_url" 2>/dev/null) || _code=000
  else
    # wget -S writes the status line(s) to stderr; keep the last one so a
    # redirect chain reports the final code.
    if wget -S -O "$_body" "$_url" 2>"$tmp/api_hdr"; then
      _code=200
    else
      _code=$(sed -n 's#^[[:space:]]*HTTP/[0-9.]*[[:space:]]*\([0-9][0-9][0-9]\).*#\1#p' \
                "$tmp/api_hdr" | tail -n1)
      [ -n "$_code" ] || _code=000
    fi
  fi
  case "$_code" in
    2??) cat "$_body" ;;
    403) die "GitHub API returned 403 (rate limited). Wait a few minutes, or set HANDY_TOOLS_VERSION to install a specific version without the API lookup." ;;
    404) die "GitHub API returned 404 — no release found for $REPO. The repository may have no published release yet, or the repo slug is wrong. Set HANDY_TOOLS_VERSION to pin a version." ;;
    000) die "could not reach the GitHub API ($_url) — check your network connection." ;;
    *)   die "GitHub API request to $_url failed with HTTP $_code." ;;
  esac
}

# ---- detect OS / arch ------------------------------------------------------
uname_s=$(uname -s)
uname_m=$(uname -m)

case "$uname_s" in
  Linux)  OS=linux ;;
  Darwin) OS=darwin ;;
  *)      die "unsupported OS: $uname_s (this installer supports Linux and macOS; on Windows download the .zip from the release page)" ;;
esac

case "$uname_m" in
  x86_64|amd64) ARCH=amd64 ;;
  arm64|aarch64) ARCH=arm64 ;;
  *) die "unsupported arch: $uname_m" ;;
esac

tmp=$(mktemp -d 2>/dev/null || mktemp -d -t handy-tools-install)
trap 'rm -rf "$tmp"' EXIT INT TERM

# ---- resolve version -------------------------------------------------------
if [ -z "$VERSION" ]; then
  log "looking up latest release of $REPO"
  # Every CI-green commit ships as a calver pre-release (v{YYYY}.{M}.{D}-beta.{N}).
  # GitHub's /releases/latest skips pre-releases, so list /releases and pick
  # the newest non-draft entry. "tag_name" precedes "draft" in each entry;
  # buffer the tag and print it when "draft": false follows. No jq needed.
  api="https://api.github.com/repos/${REPO}/releases?per_page=10"
  releases_json=$(api_get "$api")
  tag=$(printf '%s\n' "$releases_json" \
    | grep -E '"(tag_name|draft)"' \
    | awk '
        /"tag_name":/ { tag=$0; next }
        /"draft":/ {
          if ($0 ~ /false/ && tag != "") { print tag; exit }
          tag=""
        }' \
    | sed -E 's/.*"tag_name"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/' || true)
  [ -n "$tag" ] || die "GitHub API returned a release list with no published (non-draft) release for $REPO. Set HANDY_TOOLS_VERSION explicitly."
  VERSION="${tag#v}"
fi

case "$VERSION" in
  v*) VERSION="${VERSION#v}" ;;
esac

log "installing $(bold "$(orange "Handy Tools v${VERSION}")") for $(amber "${OS}/${ARCH}")"

# ---- download & verify -----------------------------------------------------
asset="${PROJECT_NAME}_${VERSION}_${OS}_${ARCH}.tar.gz"
base="https://github.com/${REPO}/releases/download/v${VERSION}"

log "downloading $asset"
$DLO "$tmp/$asset" "${base}/${asset}" || die "download failed: ${base}/${asset}"

log "downloading checksums.txt"
$DLO "$tmp/checksums.txt" "${base}/checksums.txt" || die "checksums download failed"

# Pick whichever sha256 tool exists. macOS ships shasum; most Linux ships sha256sum.
if command -v sha256sum >/dev/null 2>&1; then
  SHA="sha256sum"
elif command -v shasum >/dev/null 2>&1; then
  SHA="shasum -a 256"
else
  die "no sha256 tool found (need sha256sum or shasum)"
fi

expected=$(grep "  ${asset}\$" "$tmp/checksums.txt" | awk '{print $1}')
[ -n "$expected" ] || die "no checksum entry for $asset in checksums.txt"
got=$(cd "$tmp" && $SHA "$asset" | awk '{print $1}')
[ "$expected" = "$got" ] || die "checksum mismatch: expected $expected, got $got"
ok "checksum verified"

# ---- install ---------------------------------------------------------------
mkdir -p "$INSTALL_DIR"
mkdir "$tmp/pkg"
( cd "$tmp/pkg" && tar -xzf "../$asset" )
[ -f "$tmp/pkg/handy" ] || die "expected handy in the archive but it was missing"

# Install every known binary the archive carries. A pinned Go-era release
# still ships htools & co, so keep those; otherwise remove leftovers from an
# earlier Go install so the old commands don't linger next to the new handy.
for bin in handy $LEGACY_BINS; do
  if [ -f "$tmp/pkg/$bin" ]; then
    install -m 0755 "$tmp/pkg/$bin" "$INSTALL_DIR/$bin"
    ok "installed $(amber "$INSTALL_DIR/$bin")"
  elif [ "$bin" != "handy" ] && [ -e "$INSTALL_DIR/$bin" ]; then
    rm -f "$INSTALL_DIR/$bin" && ok "removed legacy $INSTALL_DIR/$bin"
  fi
done

# ---- agent skill -----------------------------------------------------------
if [ -f "$tmp/pkg/skills/handy/SKILL.md" ] && [ "$NO_SKILL" != "1" ]; then
  if [ -d "$CLAUDE_DIR" ] || [ "$WITH_SKILL" = "1" ]; then
    mkdir -p "$(dirname "$SKILL_FILE")"
    install -m 0644 "$tmp/pkg/skills/handy/SKILL.md" "$SKILL_FILE"
    ok "installed agent skill $(amber "$SKILL_FILE")"
  else
    log "no $CLAUDE_DIR found; skipping the agent skill (re-run with --with-skill to install it)"
  fi
fi

# Point MCP setups still wired to the old htools-mcp at `handy mcp`. Print the
# fix only: client configs are the user's files.
for cfg in "$HOME/.claude.json" \
           "$HOME/.config/Claude/claude_desktop_config.json" \
           "$HOME/Library/Application Support/Claude/claude_desktop_config.json"; do
  if [ -f "$cfg" ] && grep -q 'htools-mcp' "$cfg" 2>/dev/null; then
    warn "$cfg still points an MCP server at htools-mcp, which is gone. The server is now \`handy mcp\`:"
    echo "    $(orange "claude mcp remove handy-tools && claude mcp add -s user handy-tools -- \"$INSTALL_DIR/handy\" mcp")"
    echo "    $(dim '(Claude Desktop: set "command" to the handy path and "args" to ["mcp"])')"
  fi
done

# Warn if the install dir is not on PATH.
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) warn "$INSTALL_DIR is not on your PATH; add it to your shell rc:
     export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac

# ---- optional system tools -------------------------------------------------
# Same list as `handy doctor` (src/external.rs). Everything else is built in.
needed_for() {
  case "$1" in
    unrar) echo "extract .rar archives (7z can do it too)" ;;
    7z)    echo "extract split .7z.001 sets, and .rar without unrar" ;;
    *)     echo "" ;;
  esac
}

missing=""
for t in unrar 7z; do
  case "$t" in
    7z)    command -v 7z >/dev/null 2>&1 || command -v 7zz >/dev/null 2>&1 || command -v 7za >/dev/null 2>&1 || missing="$missing $t" ;;
    unrar) command -v unrar >/dev/null 2>&1 || command -v unrar-free >/dev/null 2>&1 || missing="$missing $t" ;;
  esac
done
missing=${missing# }

if [ -z "$missing" ]; then
  ok "optional tools found: rar and split 7z are supported"
else
  echo
  echo "$(amber 'Optional tools not installed') (only needed for .rar and split .7z.001; everything else is built in):"
  for t in $missing; do
    printf '  %s %-6s %s\n' "$(dim '-')" "$(orange "$t")" "$(needed_for "$t")"
  done
fi

# Detect package manager for install hints / auto-install.
PM=""
PM_INSTALL=""
if [ "$OS" = "darwin" ] && command -v brew >/dev/null 2>&1; then
  PM=brew; PM_INSTALL="brew install"
elif command -v apt-get >/dev/null 2>&1; then
  PM=apt;  PM_INSTALL="sudo apt-get install -y"
elif command -v dnf >/dev/null 2>&1; then
  PM=dnf;  PM_INSTALL="sudo dnf install -y"
elif command -v pacman >/dev/null 2>&1; then
  PM=pacman; PM_INSTALL="sudo pacman -S --noconfirm"
fi

# Map tool -> package name per package manager (this list is its own source of truth).
pkg_for() {
  case "$1:$2" in
    apt:unrar)    echo "unrar" ;;
    apt:7z)       echo "7zip" ;;
    dnf:unrar)    echo "unrar" ;;
    dnf:7z)       echo "p7zip p7zip-plugins" ;;
    pacman:unrar) echo "unrar" ;;
    pacman:7z)    echo "7zip" ;;
    brew:unrar)   echo "sevenzip" ;; # brew has no unrar; 7zz extracts RAR
    brew:7z)      echo "sevenzip" ;;
    *) echo "" ;;
  esac
}

if [ -n "$missing" ] && [ -n "$PM" ]; then
  seen=""
  for t in $missing; do
    for p in $(pkg_for "$PM" "$t"); do
      case " $seen " in *" $p "*) ;; *) seen="$seen $p" ;; esac
    done
  done
  seen=${seen# }
  cmd="$PM_INSTALL $seen"
  echo
  echo "Detected package manager: $(amber "$PM")"
  echo "To install them:"
  echo "    $(orange "$cmd")"
  if [ "$INSTALL_DEPS" = "1" ]; then
    run=0
    if [ "$ASSUME_YES" = "1" ]; then
      run=1
    elif confirm 'Run it now? [y/N]'; then
      run=1
    fi
    if [ "$run" = "1" ]; then
      log "running: $cmd"
      sh -c "$cmd"
    else
      echo "Skipped — run the command above when you're ready."
    fi
  fi
elif [ -n "$missing" ]; then
  echo
  echo "No supported package manager detected (apt/dnf/pacman/brew). Install unrar or 7z manually if you need them."
fi

echo
log "done. Try: $(orange "handy --help")"
log "      or:  $(orange "handy")  $(dim '# browse, extract and compress in the terminal')"
log "      MCP: $(orange "claude mcp add -s user handy-tools -- \"$INSTALL_DIR/handy\" mcp")"
