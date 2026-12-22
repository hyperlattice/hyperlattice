# Hyperlattice agent notes

Validate before committing:

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

The desktop app's interface is in `ui/`, a copy of T3 Code's web app. After changing it, run `npx --yes pnpm@12.26.0 typecheck` and then `npx --yes pnpm@12.26.0 build` in `ui/`. Install its packages once with `npx --yes pnpm@12.26.0 install`. `cargo` builds the app from `ui/apps/web/dist`, so build the interface first. Build an installer with `npm run tauri build` in `apps/desktop` only when one is needed.

Keep our code in `ui/apps/web/src/hyperlattice/`, which answers the interface's requests from the daemon. Change copied files as little as possible, so a newer T3 Code can be merged in. Never bring back T3's names, logos or icons (`ui/TRADEMARK.md`). `ui/apps/web/vite/rebrand.ts` replaces the name in texts.

`apps/desktop/src` is the previous interface. It stays until its features are in `ui/`, and nothing ships it.

`ui/apps/web/src/hyperlattice/protocol.ts` mirrors `crates/core/src/observe.rs` and `crates/daemon/src/protocol.rs`. Change them together, and raise `protocol::VERSION` when an older client could no longer read the messages.

Read `docs/implementation-plan.md` before adding features. Work through its phases in order.

Builds fill up the cargo disk quickly, so make only the builds listed above. Never point `CARGO_TARGET_DIR` at a new directory to work around a locked `target/debug` binary. Skip that step and say so instead.
