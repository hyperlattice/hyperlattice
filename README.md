# Hyperlattice

Hyperlattice is being rebuilt as a coordination layer for coding agents across tools and machines. Keep using T3 Code, Claude Code, Codex, Cursor or whatever you like. Hyperlattice's job is to show what every agent is changing and warn before two of them collide.

The plan is in [docs/implementation-plan.md](docs/implementation-plan.md). **The live diff view, desktop app and loops in that plan are not built yet.** The terminal UI was removed; the last commit that has it is tagged `pre-purge`.

## What works today

```sh
cargo install --locked --path crates/cli
hyperlattice --help
```

| Command | What it does |
| --- | --- |
| `hyperlattice mux` | Persistent terminal sessions that agents can run in |
| `hyperlattice machine`, `hosts`, `nodes` | Save and reach other machines over SSH, TCP or Tailscale |
| `hyperlattice handoff` | Package a session and its workspace, restore it elsewhere |
| `hyperlattice context` | Shared key-value context, ownership claims and handoff records |

## Layout

| Crate | Contents |
| --- | --- |
| `crates/core` | Shared types |
| `crates/engine` | Agent history readers, search, context store, handoff, worktrees, usage |
| `crates/mux` | Terminal multiplexer and remote transport |
| `crates/cli` | The `hyperlattice` command |

## License

See [LICENSE](LICENSE).
