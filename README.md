# Hyperlattice

Hyperlattice is being rebuilt as a coordination layer for coding agents across tools and machines. Keep using T3 Code, Claude Code, Codex, Cursor or whatever you like. Hyperlattice's job is to show what every agent is changing and warn before two of them collide.

This is an experimental build. Start locally, then [pair machines](docs/peers.md), [set up a loop](docs/loops.md) or [host a relay](docs/hub.md). The [implementation plan](docs/implementation-plan.md) tracks the field trials and [benchmark](benchmarks/README.md) still needed before release. The last terminal UI is tagged `pre-purge`.

## What works today

```sh
cargo install --locked --path crates/cli
hyperlattice daemon start
hyperlattice threads
hyperlattice watch <thread>
```

The daemon reads local T3 Code, Claude Code, Codex, Pi, `cursor-agent` and Devin sessions. It watches their Git worktrees and attributes file changes to threads. Worktree sharing defaults to Off. Review the sharing level, deny list and digest preview before inviting other people. Automatic redaction can miss secrets.

Who made a change is inferred. A change is certain when a session log names that file at that time, likely when only one agent was active in the worktree, and otherwise unknown.


| Command | What it does |
| --- | --- |
| `hyperlattice daemon start`, `status`, `stop` | Control the background process that follows agents |
| `hyperlattice threads` | List agent threads on this machine |
| `hyperlattice watch <thread>` | Print each file change around a thread as it happens |
| `hyperlattice mux` | Persistent terminal sessions that agents can run in |
| `hyperlattice machine`, `hosts`, `nodes` | Save and reach other machines over SSH, TCP or Tailscale |
| `hyperlattice handoff` | Package a session and its workspace, restore it elsewhere |
| `hyperlattice context` | Shared key-value context, ownership claims and handoff records |
| `hyperlattice peer` | Invite, pair, list and revoke machines |
| `hyperlattice loop` | Manage membership, claims, posts and message approvals |
| `hyperlattice fork` | Export a thread's visible work as a local handoff |
| `hyperlattice hooks`, `hyperlattice mcp` | Install optional write checks and expose loop tools |
| `hyperlattice hub` | Serve a relay or administer an organization |

### Desktop app

Shows the same threads with a live view of each edit, a replay of earlier ones, and a diff since the thread started or since the last commit. It starts the daemon if needed.

Use Environment for a configured web app and Terminal for a persistent local shell in the thread's folder. Start a CLI agent inside that shell to interact with it there. Existing terminals opened elsewhere stay separate. Other people's sessions are read-only.

```sh
(cd ui && npx --yes pnpm@12.26.0 install)
cd apps/desktop
npm ci
npm run tauri build
```

The installer ends up in `target/release/bundle`.

### Settings

The desktop app's settings page and `daemon.toml` in the config folder hold the same settings. That folder is `%APPDATA%\hyperlattice` on Windows and `~/.config/hyperlattice` elsewhere. Restart the daemon after editing the file by hand.

| Setting | Default | Meaning |
| --- | --- | --- |
| `paused` | `false` | Stop recording. Changes made while paused are never recorded |
| `deny` | none | More files to never record, written like `.gitignore` entries |
| `watch_hours` | 24 | Stop following threads idle for longer than this |
| `max_log_mb` | 512 | Drop the oldest changes above this size |

## Layout

| Crate | Contents |
| --- | --- |
| `crates/core` | Shared types |
| `crates/engine` | Agent history readers, search, context store, handoff, worktrees, usage |
| `crates/daemon` | Follows threads, watches worktrees, records attributed changes, serves the local API |
| `crates/mux` | Terminal multiplexer and remote transport |
| `crates/cli` | The `hyperlattice` command |
| `crates/loop` | Membership, claims, warnings and bounded agent context |
| `crates/mcp` | Standard input/output server for agent tools |
| `crates/hub` | Encrypted peer streams, organization membership and relay |
| `apps/desktop` | The desktop app's Tauri shell |
| `ui` | The desktop app's interface, an unofficial derivative of the [T3 Code](https://github.com/pingdotgg/t3code) source code |

## License

See [LICENSE](LICENSE).
