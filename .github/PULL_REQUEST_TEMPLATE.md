## What does this change?

<!-- One or two sentences. Link the issue it fixes: "Fixes #123". -->

## Why?

## How was it tested?

<!-- New/updated tests, manual steps, screenshots for GUI changes. -->

## Checklist

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass
- [ ] Parser changes come with test cases in `crates/core/src/parse/tests.rs` (and `parse::VERSION` is bumped if existing files would be grouped differently)
- [ ] Schema changes are a **new** migration file; shipped migrations are untouched
- [ ] Docs updated where needed (README, `docs/`, CHANGELOG `Unreleased`)
- [ ] No new dependency, or the PR explains why it's needed
- [ ] No API keys, personal paths or real config in the diff
