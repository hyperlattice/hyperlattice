# Hyperlattice agent notes

Validate before committing:

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

The desktop app shows T3 Code's web app, served by T3 Code's own server. Both are copied into `ui/` (`ui/apps/web` and `ui/apps/server`). The daemon starts the server from `ui/apps/server/dist` (`crates/daemon/src/workspace.rs`), so `cargo` does not build or embed the interface. Node 24.10 or newer must be installed.

After changing `ui/`, run these there, and restart the daemon to load the result:

```
npx --yes pnpm@12.26.0 run typecheck
npx --yes pnpm@12.26.0 run build
```

Install the packages once with `npx --yes pnpm@12.26.0 install`.

Build the app with `cargo build --release -p hyperlattice -p hyperlattice-desktop --bin hyperlattice --bin hyperlattice-desktop`. There is no working installer: `npm run tauri build` does not include the server or Node yet.

Keep our code in `ui/apps/web/src/hyperlattice/` and `ui/apps/server/src/hyperlattice/`. Change copied files as little as possible, so a newer T3 Code can be merged in. Never bring back T3's names, logos or icons (`ui/TRADEMARK.md`). `ui/apps/web/vite/rebrand.ts` replaces them when it builds: names in texts, agents' tools (`t3_…` becomes `hl_…`), environment variables (`T3CODE_…` becomes `HYPERLATTICE_APP_…`), files and links. Write T3 Code's names in copied files and Hyperlattice's names everywhere else. The build fails if `ui/scripts/names.mjs` finds a name that is left.

Never lead people to a service of T3 Code's makers: its website, downloads, phone apps, feedback reports or T3 Connect.

`ui/apps/server/src/hyperlattice/guest.ts` decides what someone else's linked device may do. It refuses every request it does not name. When you merge a newer T3 Code, read the new fields of the requests it does name.

`apps/desktop/src` is the previous interface. It stays until its features are in `ui/`, and nothing ships it.

`ui/apps/web/src/hyperlattice/links.ts` mirrors the link messages in `crates/daemon/src/protocol.rs`. Change them together, and raise `protocol::VERSION` when an older client could no longer read the messages.

Read `docs/implementation-plan.md` before adding features. Work through its phases in order.

Builds fill up the cargo disk quickly, so make only the builds listed above. Never point `CARGO_TARGET_DIR` at a new directory to work around a locked `target/debug` binary. Skip that step and say so instead.
