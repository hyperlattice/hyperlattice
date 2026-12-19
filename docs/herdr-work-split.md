# Herdr feature work: who owns what

Two Devin sessions are working in this checkout (`C:\Users\roylu\hyperlattice`, branch `main`) on the same goal: bring Herdr's remote machines, agent status, orchestration, and sidebar ideas into Hyperlattice. This file splits the work by path so neither session edits a file the other owns.

- **Session A (UI)**: the session that created `crates/tui/src/terminal/{agent,modes,overlays,rail,selection}.rs`.
- **Session B (server and CLI)**: the session that wrote this file.

If you are a Devin session reading this, find your lane below and stay inside it. If you need a change in the other lane, add a line under [Requests](#requests) instead of making the edit.

## Session A owns: the TUI

Everything the user sees inside the `hyperlattice` window.

| Path | Notes |
| --- | --- |
| `crates/tui/src/terminal/**` | Rail, agent rows, context menus, Goto picker, machines modal, modes, selection |
| `crates/tui/src/app.rs`, `runtime.rs`, `layout.rs`, `model.rs` | |
| `crates/tui/src/sidebar/**`, `header.rs`, `help.rs`, `picker.rs`, `inspector.rs`, `composer/**`, `transcript/**`, `settings/**`, `tree.rs` | |
| `crates/tui/src/prefs.rs`, `keymap.rs`, `theme.rs`, `crates/tui/themes/**` | All customization that lives in prefs, keybindings, and themes |
| `crates/tui/tests/**` except the files listed for Session B | |
| Every other file that is already modified in `git status` and not listed for Session B | Session B will not touch existing uncommitted edits |

Session A's existing 28-line working-directory fix in `crates/mux/src/server.rs` stays as it is. From now on Session A makes no further edits under `crates/mux/`.

## Session B owns: the mux server, its wire protocol, and the command line

No file here draws anything in the TUI.

| Path | Notes |
| --- | --- |
| `crates/mux/**` | Server, wire, client, CLI, tests, examples |
| `crates/tui/src/hosts.rs`, `node_config.rs` | Saved host and node storage |
| `crates/tui/src/machine.rs` (new) | `hyperlattice machine ...` commands |
| `crates/tui/src/orchestrate/**`, `crates/engine/src/orchestrator/**`, `crates/core/src/orchestration*.rs` | Existing `hyperlattice orchestrate` |
| `crates/tui/tests/machine.rs`, `crates/tui/tests/agent_cli.rs` (new) | |
| `docs/herdr-work-split.md`, `docs/herdr-decisions.tsv` (new) | This file and Session B's decision log |

### What Session B builds, in order

1. **Named agents on mux panes (orchestration).** New `hyperlattice mux agent` commands, backed by new requests in `crates/mux/src/wire.rs` and a new `crates/mux/src/agents.rs`:
   - `agent start <name> --kind <kind> --pane <pane> -- <args>` starts an agent in an existing shell pane and returns once it is ready.
   - `agent list`, `agent get <target>`, `agent rename <target> <name>`, where a target is a live agent name or a pane ID.
   - `agent prompt <target> <text> [--wait]`, `agent send-keys`, `agent read`.
   - `agent wait <target> --until idle|blocked|done` so one agent can wait until another is blocked or finished instead of polling.
   - Reports back to the caller: when a started agent finishes, exits, or blocks, the mux delivers a report to the pane that started it.
   - All creation commands print JSON with the IDs they created.
2. **Agent state for agents that do not report it.** The mux server already stores `ProgramState` (idle, working, done, blocked, error) from programs that report it. Add screen-based detection in a new `crates/mux/src/detect.rs` for agents that do not, with per-agent rule files and `agent explain <target>` to show which rule matched. Output goes through the existing `PaneInfo.activity` and `program_records` fields, so Session A's rail can read it without a protocol change.
3. **Saved machines on the command line.** `hyperlattice machine add|list|status|reconnect|rename|enable|disable|remove` on top of the existing `hosts.json`, with `--json` on `list` and `status`. Status distinguishes online, auth failure, other error, and offline.
4. **Remote targeting.** `hyperlattice --machine <label> mux agent ...` routes the agent commands above to a saved machine over the existing SSH and Tailscale transport.

### What Session B does not build

Anything visual: sidebar threads, rail, tabs, menus, mouse handling, pickers, themes, keybindings, and sidebar row layouts. Those are Session A's.

## Shared files

These need a line or two from both lanes. The rule is: add only, never reformat or reorder, and keep each addition to the lines shown.

| File | Session B's only edits |
| --- | --- |
| `crates/tui/src/main.rs` | One `Machine { ... }` variant in the top-level command enum, one match arm that calls `machine::run`, one global `--machine` flag |
| `crates/tui/src/lib.rs` | One line: `pub mod machine;` |
| `crates/mux/src/lib.rs` | Session B only |
| `Cargo.toml`, `Cargo.lock` | Whoever adds a dependency says so under Requests first |
| `README.md` | Session B appends to the "Terminal multiplexor" section only, after the code is verified |

Session B makes the `main.rs` and `lib.rs` edits last, in one short pass, after checking that Session A has not written to those files in the previous two minutes.

## The contract between the lanes

Session A reads agent and machine state through these existing types. Session B keeps them backward compatible: fields may be added with `#[serde(default)]`, nothing is renamed or removed.

- `hl_mux::model::PaneInfo` and `PaneActivityInfo`: `activity: PaneActivity`, `program_records: Vec<ProgramStatusRecord>`.
- `hl_mux::model::ProgramState`: `Idle | Working | Done | Blocked | Error`, with `ProgramBlockedKind` giving the reason for `Blocked`.
- `crate::hosts::load`, `read_host_session_cache`, `refresh_topology_caches`, and `HostsCommand::{Add, Remove}`, which `runtime.rs` already calls. Their signatures do not change.

New agent names will arrive as an added optional field `agent_name: Option<String>` on `PaneInfo`.

## Rules for both sessions

1. **No git state changes.** No commit, stash, branch switch, checkout, reset, or restore until the user says so. Both lanes' work is uncommitted in one tree, and any of those would move the other session's files.
2. **Format only your own files.** Do not run `cargo fmt --all`; it rewrites the other lane's files mid-edit. Session B runs `cargo fmt -p hl-mux` and `rustfmt` on its own files in `crates/tui`.
3. **Build per crate.** Session B checks with `cargo clippy -p hl-mux --all-targets -- -D warnings` and `cargo test -p hl-mux`, so a half-finished TUI edit does not block it. A failure in the other lane's code is reported under Requests, not fixed.
4. **Do not delete or move a file you did not create.**
5. **The full workspace check from `AGENTS.md` runs once**, at the end, after both sessions have stopped writing.

## Known state when this was written

`cargo check --workspace --all-targets` fails in the `hyperlattice` crate with five errors, all in Session A's lane and all consistent with work in progress:

- `app.rs` calls `terminal::captures_input` and `terminal::view_overlay`, which `terminal/mod.rs` does not define yet.
- A `match effect` in `runtime.rs` does not cover `Effect::OpenUrl`, `AddRemoteHost`, `RemoveRemoteHost`, and `RefreshRemoteHosts`.
- The `Prefs` literal in the `prefs.rs` tests is missing `terminal_rail_open`, `terminal_tab_bar_bottom`, and `terminal_distinct_symbols`.

## Requests

Add a dated line here when you need something from the other lane. Remove it when it is done.

- _none yet_

## Session B status (updated 2026-12-19 14:48)

The session that wrote this file ended at 14:35 before it wrote any code. A new Devin session took over the Session B lane at 14:47 and runs it with subagents. The lane, the contract, and the rules above are unchanged.

- Each Session B feature has one file in `docs/herdr-features/`. Read the file for a feature before you build anything close to it. The file lists what the feature does, which files it owns, and what the TUI can read from it.
- Session B builds into `target/lane-b` (`CARGO_TARGET_DIR`), so its cargo runs do not wait on Session A's build lock.

| Feature file | Scope | Files |
| --- | --- | --- |
| `docs/herdr-features/mux-agents.md` | `hyperlattice mux agent ...` commands, agent names, reports to the starting pane | `crates/mux/src/agents.rs`, plus `wire.rs`, `server.rs`, `cli.rs`, `model.rs` |
| `docs/herdr-features/agent-detection.md` | Screen-based agent state rules and `agent explain` | `crates/mux/src/detect.rs`, `crates/mux/detect/**` |
| `docs/herdr-features/machine-cli.md` | `hyperlattice machine ...` | `crates/tui/src/machine.rs`, `crates/tui/tests/machine.rs` |
| `docs/herdr-features/remote-targeting.md` | `hyperlattice --machine <label> mux agent ...` | `crates/tui/src/machine.rs`, 16 added lines in `crates/tui/src/main.rs` |

All four features are built and verified as of 15:40. Screen detection is wired into the mux server; see `agent-detection.md`. A second round finished at 16:30 (agent done/seen state, `agent focus`, name persistence in `<mux root>/agents.json`, `pane send-text|run|wait-output`, `agent skill`, and detection rules for claude, codex, devin and cursor checked against the real tools). Session B is not writing to any file now. Session B's work under `crates/mux/**`, `crates/tui/src/main.rs`, `crates/tui/tests/machine.rs` and `docs/` is not committed.

Notes for Session A:

- `PaneInfo.agent_name` and `PaneActivityInfo.agent_name` carry the agent name.
- A pane whose state comes from screen detection has one `program_records` entry with id `@detect`; `app` is the agent id.
- `hyperlattice mux agent read --lines N` prints the last N lines that end at the last line with text.
- `crates/tui/src/lib.rs` has one Session B line (`pub mod machine;`). `crates/tui/src/main.rs` has the `Machine` variant and arm, the global `--machine` flag, and two short routing blocks.
- An agent that finished and has not been focused reports `PaneActivity::Done`; a `Focus` request or `mux agent focus` turns it into `Idle`. Codex and Devin report their own state, and end a turn in `done`.
