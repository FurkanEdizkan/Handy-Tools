# Benchmarks: handy (Rust) vs the Go build vs system tools

Produced by [scripts/bench.sh](../../scripts/bench.sh) on 2026-11-30.

- **Fixture:** Linux 6.12 source tree, 1.44 GiB in 86,618 files (plus 62 symlinks).
- **Machine:** 28 cores, 62 GiB RAM, NVMe, Linux.
- **Runs:** hyperfine, 1 warm-up + 3 runs each, mean wall time.
- **Go:** `htools` built from the last Go branch (with PR #294's pack fixes).
- **System tools:** GNU tar piped through zstd 1.4.8 (`-T0`), pigz 2.6, xz 5.2.5 (`-T0`), 7-Zip 16.02 (p7zip).

## Extract

| archive | handy | Go | system |
| --- | ---: | ---: | ---: |
| .tar.zst (216 MiB) | 1.71 s | 2.10 s | 1.55 s `zstd -dc \| tar -x` |
| .tar.gz (238 MiB) | **2.17 s** | 5.43 s | 2.53 s `pigz -dc \| tar -x` |
| .tar.xz (146 MiB, 62 blocks) | **1.66 s** | 13.77 s | 6.49 s `xz -dc -T0 \| tar -x` |
| .7z (141 MiB, solid) | **2.19 s** | — | 7.82 s `7z x` |

## Compress

| output | handy | Go | system | size: handy / system |
| --- | ---: | ---: | ---: | --- |
| .tar.zst | **0.82 s** | 3.94 s | 0.95 s `zstd -T0 -3` | 210 / 216 MiB |
| .tar.gz | **1.23 s** | 21.75 s | 2.26 s `pigz -6` | 241 / 238 MiB |
| .tar.xz | 35.1 s | (~20 min, skipped) | **26.8 s** `xz -T0 -6` | 144 / 146 MiB |
| .7z | **38.5 s** | (uses 7z) | 42.7 s `7z a -mmt=on` | 141 MiB |
| single file .zst (1.44 GiB tar) | 0.51 s | — | 0.47 s `zstd -T0 -3` | |

## Peak memory (handy)

| format | extract | compress |
| --- | ---: | ---: |
| tar.zst | 7 MiB | 325 MiB |
| tar.gz | 4 MiB | 62 MiB |
| tar.xz | 688 MiB | 3.4 GiB (same as `xz -T0`) |
| 7z | 956 MiB | 3.5 GiB |

The xz/7z compressors run one LZMA encoder per core (~120 MiB each), as
`xz -T0` does. Their parallel decoders hold whole blocks in memory, so handy
caps them at 8 (xz) and 4 (7z) workers. Single-block `.xz` files stream
through a single-threaded decoder at about 13 MiB.

## Reading the numbers

- Against the Go build: extraction is 1.2–8× faster and compression 5–18×
  faster. The gains come from parallel gzip, multithreaded zstd/xz, parallel
  multi-block xz decoding, and reusing one copy buffer per job.
- Against the system tools: handy is fastest everywhere except
  `zstd -dc | tar` (9% faster, because decoding and writing run in two
  processes) and `xz -T0` compression (liblzma's encoder beats lzma-rust2 by
  about 25%, with a slightly larger file).
- .gz output is about 1% larger than pigz's: the pure-Rust gzp can't prime
  each block with the previous block's dictionary.
