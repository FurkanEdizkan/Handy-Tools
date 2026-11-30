#!/usr/bin/env bash
# Benchmark handy against the last Go build and the system tools.
#
#   scripts/bench.sh [/path/to/go/htools]
#
# Fixture: the Linux kernel source tree (~1.5 GiB, ~90k files), downloaded once
# into $BENCH_DIR (default /var/tmp/handy-bench). Needs hyperfine, zstd, pigz,
# xz and GNU tar. Pass the Go htools binary to include it (build it from the
# feat/gui-open-files branch: `go build -o /var/tmp/htools-go ./cmd/htools`).
# Results land in $BENCH_DIR/*.md; paste them into docs/benchmarks/.
set -euo pipefail

GO=${1:-}
[ -n "$GO" ] && GO=$(realpath "$GO")
HANDY=$(realpath "${HANDY:-target/release/handy}")
RUNS=${RUNS:-3}
W=${BENCH_DIR:-/var/tmp/handy-bench}
KERNEL=${KERNEL:-6.12}

for t in hyperfine zstd pigz xz tar; do
  command -v "$t" >/dev/null || { echo "missing $t" >&2; exit 1; }
done
mkdir -p "$W" && cd "$W"

if [ ! -d src ]; then
  curl -fsSL "https://cdn.kernel.org/pub/linux/kernel/v${KERNEL%%.*}.x/linux-${KERNEL}.tar.xz" | xz -dc | tar -x
  mv "linux-${KERNEL}" src
fi
[ -f src.tar ] || tar -cf src.tar src                # one big file for the bare-stream case
[ -f src.tar.zst ] || zstd -q -T0 src.tar -o src.tar.zst
[ -f src.tar.gz ] || pigz -k src.tar
[ -f src.tar.xz ] || xz -T0 -k src.tar               # multi-block, like most downloads

for f in tar.zst tar.gz tar.xz; do
  case $f in
    tar.zst) dec='zstd -dc -T0'; enc='zstd -T0 -3' ;;
    tar.gz)  dec='pigz -dc';     enc='pigz -6' ;;
    tar.xz)  dec='xz -dc -T0';   enc='xz -T0 -6' ;;
  esac

  args=(-n handy "$HANDY x src.$f -o out -q")
  [ -n "$GO" ] && args+=(-n go "$GO extract --quiet --out out src.$f")
  args+=(-n system "$dec src.$f | tar -x -C out")
  hyperfine --shell=bash -w1 -r"$RUNS" --export-markdown "extract-$f.md" --prepare 'rm -rf out && mkdir out' "${args[@]}"

  # Go's xz writer is single-threaded and takes ~20 min per run on this tree;
  # set GO_XZ=1 to include it anyway.
  go_c=$GO
  [ "$f" = tar.xz ] && [ -z "${GO_XZ:-}" ] && go_c=
  args=(-n handy "$HANDY c src -o out.$f -q")
  [ -n "$go_c" ] && args+=(-n go "$GO pack --quiet --format $f --output out.$f src")
  args+=(-n system "tar -cf - src | $enc > out.$f")
  hyperfine --shell=bash -w1 -r"$RUNS" --export-markdown "compress-$f.md" --prepare 'rm -f out.*' "${args[@]}"

  # Output size, to keep speed honest against ratio.
  for t in handy go system; do
    [ "$t" = go ] && [ -z "$go_c" ] && continue
    rm -f "out.$f"
    case $t in
      handy)  "$HANDY" c src -o "out.$f" -q >/dev/null ;;
      go)     "$GO" pack --quiet --format "$f" --output "out.$f" src ;;
      system) tar -cf - src | $enc > "out.$f" ;;
    esac
    echo "$f $t $(stat -c %s "out.$f")" | tee -a sizes.txt
  done
done

hyperfine --shell=bash -w1 -r"$RUNS" --export-markdown stream-zst.md --prepare 'rm -f out.zst' \
  -n handy "$HANDY c src.tar -o out.zst -q" -n zstd 'zstd -q -T0 -3 src.tar -o out.zst'

# 7z: handy (solid LZMA2) vs the 7-Zip binary, if installed.
if command -v 7z >/dev/null; then
  hyperfine --shell=bash -w1 -r"$RUNS" --export-markdown compress-7z.md --prepare 'rm -f out.7z' \
    -n handy "$HANDY c src -o out.7z -q" -n 7z '7z a -bd -mmt=on out.7z src >/dev/null'
  "$HANDY" c src -o src.7z -q --overwrite >/dev/null
  hyperfine --shell=bash -w1 -r"$RUNS" --export-markdown extract-7z.md --prepare 'rm -rf out && mkdir out' \
    -n handy "$HANDY x src.7z -o out -q" -n 7z '7z x -bd -y -oout src.7z >/dev/null'
fi

# Peak memory of every handy operation.
: > rss.txt
for f in tar.zst tar.gz tar.xz 7z; do
  [ -f "src.$f" ] || continue
  rm -rf out && mkdir out
  x=$(command time -f %M "$HANDY" x "src.$f" -o out -q 2>&1 >/dev/null | tail -1)
  rm -f "out.$f"
  c=$(command time -f %M "$HANDY" c src -o "out.$f" -q 2>&1 >/dev/null | tail -1)
  echo "$f extract_kb=$x compress_kb=$c" | tee -a rss.txt
done
echo "results in $W"
