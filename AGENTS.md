# Hyperlattice agent notes

Validate before committing:

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

Read `docs/implementation-plan.md` before adding features. Work through its phases in order.

Builds fill up the cargo disk quickly, so make only the builds listed above. Never point `CARGO_TARGET_DIR` at a new directory to work around a locked `target/debug` binary. Skip that step and say so instead.
