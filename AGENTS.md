# Hyperlattice agent notes

## Required validation

Run these from the repository root before committing:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Use `cargo run -p hyperlattice --engine fake` for a demo UI. `crates/tui/tests/pty_smoke.rs` covers behavior that needs a real terminal.

## Architecture invariants

- `hl-core` holds domain types and the serializable engine protocol; `hl-engine` owns engine IO; `hyperlattice` is the UI.
- UI updates are pure state transitions that return actions/effects. Runtime code executes IO.
- User actions use registered command IDs routed to their owning module.
- Widgets use theme roles, the layout solver, capabilities, and account IDs rather than ad hoc colors, geometry, provider branches, or provider-only identity.
- Test behavior through public updates, effects, or rendered output.
