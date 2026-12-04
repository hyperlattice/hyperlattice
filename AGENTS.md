# Hyperlattice agent notes

## Validate before committing

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

Use `cargo run -q -p hyperlattice --example frame -- <width> <height> [keys...]` for a text UI frame. Use `crates/tui/tests/pty_smoke.rs` for behavior only a real terminal can prove. Test UI behavior with the fake engine (`crate::testing::booted` or `--engine fake`) and temporary `--config-dir`/`--data-dir`; never use real accounts in tests.

## Judgment calls

- Prefer encoding architecture in types, compile-time checks, `architecture_tests.rs`, lints, or behavior tests rather than documenting it here.
- Test behavior through `app::update`, a module's public `update`, or rendered output; do not couple tests to private state.
- Keep layout decisions in `layout::compute`; module views read `cx.layout` and stay inside their area.
- Route IO through `Effect` and `runtime.rs`. Use `hl_engine::process::command` or `blocking_command` for background CLI processes so Windows console isolation stays intact.
