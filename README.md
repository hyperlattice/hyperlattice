# Hyperlattice

Hyperlattice is being rebuilt as a coordination layer for coding agents across tools and machines. Keep using T3 Code, Claude Code, Codex, Cursor or whatever you like. Hyperlattice's job is to show what every agent is changing and warn before two of them collide.

Its app is an unofficial derivative of the [T3 Code](https://github.com/pingdotgg/t3code) source code. It is not made, endorsed or supported by T3 Tools, Inc.

This is an experimental build. Start with the [desktop app](#desktop-app). The command line can also [pair machines](docs/peers.md), [set up a loop](docs/loops.md) and [host a relay](docs/hub.md). The [implementation plan](docs/implementation-plan.md) tracks the field trials and [benchmark](benchmarks/README.md) still needed before release. The last terminal UI is tagged `pre-purge`.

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
| `hyperlattice app thread`, `project`, `workflow`, … | Use the app from a terminal. `hyperlattice app --help` lists every command |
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

The app is T3 Code's interface and server with our name, plus a People section. Projects, threads, providers, approvals, diffs, terminals and settings work as they do in T3 Code. It uses the Claude Code, Codex and other tools that you are already signed in to. Set them up under Settings → Providers.

There are three ways to work with others:

| What you want | How | What they need |
| --- | --- | --- |
| Show one thread to someone | "Share with guest" in the thread's menu | A browser |
| Let someone work in your projects | + next to People → "Someone else" | Hyperlattice |
| Use another computer of yours | + next to People → "My own device" | Hyperlattice on that computer |

The last two make a link that works once, within 24 hours. The devices then stay connected, across networks and without Tailscale. Choose a person, then a device, to start a thread there.

Someone else sees every thread in the projects you share with them. They can start threads there without asking you, with your Claude Code or Codex and on your usage. Their agents may edit the project. Most other actions wait for you, but an agent can still read other files on your computer. Only invite people you trust. The menu next to People has Pause.

"Share with guest" opens a temporary public address through Cloudflare while the link is open. The guest sees the thread, and each message they send waits for you.

To keep related threads together, choose Organize → "Add to group…" in a thread's menu. "Copy link" there gives a `hyperlattice://` link that opens the thread in the app of anyone who is linked to that device.

A project can keep its settings in `hyperlattice.json`, which has the format of T3 Code's `t3.json`. Rename the file if a project already has one.

You need Node 24.10 or newer. There is no installer yet, so build it:

```sh
(cd ui && npx --yes pnpm@12.26.0 install && npx --yes pnpm@12.26.0 run build)
cargo build --release -p hyperlattice -p hyperlattice-desktop --bin hyperlattice --bin hyperlattice-desktop
target/release/hyperlattice-desktop
```

### Settings

The daemon reads `daemon.toml` in the config folder. The desktop app keeps its own settings in `workspace` there. The config folder is `%APPDATA%\hyperlattice` on Windows and `~/.config/hyperlattice` elsewhere. Restart the daemon after editing the file by hand.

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
| `ui` | The desktop app's interface and server, an unofficial derivative of the [T3 Code](https://github.com/pingdotgg/t3code) source code |

## License

See [LICENSE](LICENSE).
