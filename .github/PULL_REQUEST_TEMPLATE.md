<!--
  PR title MUST follow Conventional Commits, e.g.
    feat(engine): detect multi-part RAR volumes
    fix(tui): don't crash in an empty directory
  See docs/PR_GUIDELINES.md for the full checklist.
-->

## Summary

<!-- What changed and why? Describe the user-visible effect. -->

## Type of change

- [ ] feat — new feature
- [ ] fix — bug fix
- [ ] docs — documentation only
- [ ] refactor — no behavior change
- [ ] perf — performance
- [ ] test — tests only
- [ ] build / ci — tooling
- [ ] chore — other

## Linked issues

Closes #

## Test plan

<!-- Commands you ran, fixtures you used, manual verification steps. -->

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass locally
- [ ] Added or updated tests
- [ ] Updated README / docs if user-facing

## Checklist

- [ ] PR targets `test`, not `main`
- [ ] Title follows Conventional Commits
- [ ] One logical change per PR
- [ ] Format logic stays in the engine modules, not in main.rs / tui.rs / mcp.rs
- [ ] AGENTS.md and the skill updated if CLI flags, JSON output, error codes or MCP tools changed
- [ ] System binary requirements (if any) handled gracefully when missing
