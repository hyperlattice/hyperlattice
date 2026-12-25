# Hyperlattice agent notes

Validate before committing:

```
node scripts/check.mjs
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

After changing `ui/`, there: `npx --yes pnpm@12.26.0 run typecheck`, then `run build`.

`ui/` is a copy of T3 Code. Change copied files as little as possible, so a newer one can be merged in. Never lead people to a service of its makers: website, downloads, phone apps, feedback reports or T3 Connect.

Builds fill up the disk, so make no others. Never point `CARGO_TARGET_DIR` at a new directory to get around a locked binary. Skip that step and say so.
