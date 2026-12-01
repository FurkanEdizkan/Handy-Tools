# Contributing to Handy Tools

Thanks for your interest in Handy Tools! This document explains how to set up
your environment, the branching model, and the rules we ask contributors to
follow.

## Code of conduct

By participating you agree to abide by our [Code of Conduct](CODE_OF_CONDUCT.md).
Be kind. Assume good faith.

## Prerequisites

- [rustup](https://rustup.rs) — the pinned toolchain in `rust-toolchain.toml`
  installs itself on the first `cargo` command.
- A C compiler (for the bundled zstd).
- Optional, to exercise every test locally: `7z` (interop with 7-Zip split sets) and `unrar`.

## Getting started

```sh
git clone https://github.com/FurkanEdizkan/Handy-Tools.git
cd Handy-Tools
git checkout test          # always branch off test, never main
git switch -c feat/my-thing
cargo test
cargo run -- help
```

Before pushing:

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo deny check           # licenses/advisories, if you added a dependency (cargo install cargo-deny)
```

## Branching model

Handy Tools uses a two-trunk model.

```text
contributors  ->  feature/*  ->  PR into test  ->  CI green  ->  merged into test
                                                                       |
                                                          automated PR test -> main
                                                                       |
                                                                  CI green
                                                                       v
                                                                main (stable)
```

- **`main`** is the stable branch. Releases are tagged from `main`. **Never**
  open a PR directly into `main`.
- **`test`** is the integration branch. All contributor PRs target `test`.
- A scheduled GitHub workflow opens (or updates) a PR from `test` into `main`
  whenever `test` is green. Maintainers review and merge that PR to ship.

## Pull request workflow

1. Create a topic branch off `test`. Use prefixes: `feat/`, `fix/`,
   `docs/`, `refactor/`, `chore/`, `ci/`, `test/`.
2. Make your changes. Add or update tests.
3. Ensure fmt, clippy and `cargo test` pass locally.
4. Push and open a PR **into `test`**. Fill out the PR template.
5. Address review feedback. CI must be green before merge.
6. Maintainers merge with a merge commit (not squash). Your PR title becomes
   the merge commit message, so it must follow Conventional Commits — and
   because every commit on your branch is preserved in history, write those
   cleanly and Conventionally too.

Read [docs/PR_GUIDELINES.md](docs/PR_GUIDELINES.md) for the full checklist.

## Commit messages

We follow [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/).

Format:

```text
<type>(<scope>): <subject>

[optional body]

[optional footer(s)]
```

Allowed `type`s: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`,
`build`, `ci`, `chore`, `revert`.

Common scopes: `engine`, `cli`, `tui`, `mcp`, `skill`, `install`, `ci`,
`release`, `deps`, `docs`.

Examples:

- `feat(engine): detect multi-part RAR volumes`
- `fix(tui): don't crash in an empty directory`
- `docs: clarify system dependency table`

Breaking changes use `!` and a `BREAKING CHANGE:` footer:

```text
feat(mcp)!: rename archive_extract's `path` argument to `source`

BREAKING CHANGE: MCP clients must send `source`.
```

## Testing

- Unit tests sit next to the code (`#[cfg(test)] mod tests`); integration
  tests live in `tests/` and share fixture builders in `tests/common/`.
- Build archives at runtime (tar/zip/7z writers in the test helpers) instead
  of committing binary fixtures.
- Tests that need `7z` or `unrar` skip themselves when the tool is missing.

## Adding a format

1. Detection and naming in `src/format.rs` (extension, magic bytes).
2. A stream codec goes in `src/codec.rs` (decoder + `Encoder` variant);
   an archive container gets its own entry loop in `src/extract.rs`,
   `src/compress.rs` and `src/list.rs`, going through `local_path()` and
   the `Writer` for every entry.
3. Round-trip tests in `tests/extract.rs` / `tests/compress.rs`, plus an
   interop check against the reference tool.
4. Update the format tables in README.md, docs/CLI.md, AGENTS.md and the skill.
5. New dependency? Credit it in NOTICE and make sure `cargo deny check` passes.

## Reporting bugs / requesting features

Use the GitHub issue templates. Include your OS, `handy version`, and reproduction steps.
