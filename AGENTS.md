# Hyperlattice agent notes

Validate before committing:

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

After changing `apps/desktop/src`, also run `npm run build` in `apps/desktop`. It type-checks the frontend. Build an installer with `npm run tauri build` only when one is needed.

`apps/desktop/src/protocol.ts` mirrors `crates/core/src/observe.rs` and `crates/daemon/src/protocol.rs`. Change them together, and raise `protocol::VERSION` when an older client could no longer read the messages.

Read `docs/implementation-plan.md` before adding features. Work through its phases in order.

Builds fill up the cargo disk quickly, so make only the builds listed above. Never point `CARGO_TARGET_DIR` at a new directory to work around a locked `target/debug` binary. Skip that step and say so instead.
