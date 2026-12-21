# Hyperlattice

Hyperlattice is being rebuilt as a coordination layer for coding agents across tools and machines. Keep using T3 Code, Claude Code, Codex, Cursor or whatever you like. Hyperlattice's job is to show what every agent is changing and warn before two of them collide.

The plan is in [docs/implementation-plan.md](docs/implementation-plan.md). The daemon, its commands and the desktop app for your own machine are built. **Connecting to other people's machines, loops and warnings are not built yet.** The terminal UI was removed; the last commit that has it is tagged `pre-purge`.

## What works today

```sh
cargo install --locked --path crates/cli
hyperlattice daemon start
hyperlattice threads
hyperlattice watch <thread>
```

The daemon reads the session logs of T3 Code, Claude Code, Codex, `cursor-agent` and Devin, watches the repositories those agents work in, and records each file change with the thread that made it. Everything stays on your machine. Git-ignored files and files that usually hold credentials are never recorded.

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

### Desktop app

Shows the same threads with a live view of each edit, a replay of earlier ones, and a diff since the thread started or since the last commit. It starts the daemon if needed.

```sh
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
| `apps/desktop` | The desktop app: a Tauri shell and a React frontend |

## License

See [LICENSE](LICENSE).
