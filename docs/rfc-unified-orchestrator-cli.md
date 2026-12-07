# RFC: Unified Multi-Agent Orchestrator CLI, Native/Cloud Workers, and Shared Session Context

## Motivation

Hyperlattice already provides the core building blocks for multi-agent work:
- Multi-provider session history, account slots (including Alt accounts), usage/spend tracking, and live turns (`crates/core`, `crates/engine`)
- Headless execution with Git worktrees and NDJSON streaming (`hyperlattice exec`)
- A persistent terminal multiplexer with local and SSH-backed remote servers (`crates/mux`)
- Split-screen TUI with `/spawn` and broadcast `/orchestrate` (`crates/tui`)

Today, however, `/orchestrate` only mirrors/broadcasts the same input across panes, and protocol-wrapped chat UIs cannot expose every harness-specific native command (e.g., Devin's `/cloud`, `/handoff`, `/ssh`; Claude Code's `/compact`, `/context`; Codex's native pickers; Pi/agy interactive flows).

This RFC specifies how to evolve Hyperlattice into a **unified orchestration CLI** where:
1. Hyperlattice is the primary control plane for orchestrating multiple agents.
2. Workers can be **native external CLIs** (Claude Code, Codex, Devin, Cursor, Pi, agy, etc.) running in their own real sessions **or** **Hyperlattice-native workers**, with instant attach/detach to any worker's physical CLI.
3. Cloud workers (starting with **Devin Cloud**) and **remote SSH hosts** are first-class targets alongside local workers.
4. Sessions in an orchestration run share structured, bounded context without dumping raw transcripts across context windows.

---

## Architecture Overview

```text
                    +-------------------------------------+
                    |  Lead / Orchestrator (User or Agent)|
                    |  TUI  |  CLI  |  MCP Server / Skill |
                    +------------------+------------------+
                                       |
               +-----------------------+-----------------------+
               |                                               |
               v                                               v
+-------------------------------+               +-------------------------------+
|  Orchestrator Control Plane   |               |  Shared Context Store         |
|  (Run / Worker lifecycle,     |<------------->|  (Brief, ownership, handoffs, |
|   status events, routing)     |               |   KV facts, bounded injection)|
+------+---------+---------+----+               +-------------------------------+
       |         |         |
       v         v         v
  Structured   Live PTY   Cloud / Remote
   Workers     (hl-mux)    Workers
  - hl exec   - claude    - devin --cloud / v3 API
  - codex     - codex     - remote hl-mux (ssh://)
  - claude    - pi / agy
  - devin     - devin
```

---

## Pillar 1: Unified Orchestrator Control Plane

Upgrade orchestration from input broadcast to **task delegation, supervision, and result collection**.

### Core Types (`crates/core`)
- `OrchestrationRunId`, `WorkerId`, `WorkerLabel`
- `WorkerDriver`:
  - `Structured { provider, account, model, effort, session_id }`
  - `PtyMux { server, session, pane, command }`
  - `Cloud { provider: CloudProvider, remote_session_id, remote_url }`
- `WorkerStatus`: `Idle`, `Running`, `WaitingForApproval`, `WaitingForInput`, `Done`, `Failed`, `Cancelled`
- `OrchestrationEvent`: `WorkerSpawned`, `WorkerStatusChanged`, `WorkerOutputDelta`, `WorkerCompleted`, `ContextUpdated`

### CLI Surface (`crates/tui` / headless CLI)
```sh
hyperlattice orchestrate init [--name <run>] [--goal <text>]
hyperlattice orchestrate spawn <label> \
  --driver <structured|pty|cloud> \
  [--provider <codex|claude|devin|cursor|hyperlattice>] \
  [--account <slot>] [--model <model>] \
  [--cmd <raw-cli-command>] \
  [--worktree [--branch <name>]] \
  [--host <remote-host>] \
  [--owns <glob>...] \
  [--prompt <text>]
hyperlattice orchestrate ls [--run <id>] [--json]
hyperlattice orchestrate status <label> [--json]
hyperlattice orchestrate send <label> <prompt-or-input>
hyperlattice orchestrate read <label> [--tail <n>] [--diff] [--json]
hyperlattice orchestrate wait [<label>...] [--any] [--timeout <dur>] [--json]
hyperlattice orchestrate attach <label>
hyperlattice orchestrate cancel <label>
hyperlattice orchestrate events [--run <id>] [--json]
```

### Agent Self-Orchestration (MCP + Skill)
- Expose a local MCP server (`hyperlattice mcp-server`) and built-in skill (`hyperlattice skill setup`) so **any** lead agent (Hyperlattice chat, Claude Code, Codex, Devin, Pi) can orchestrate workers directly using structured tools:
  - `orchestrate_spawn`, `orchestrate_status`, `orchestrate_send`, `orchestrate_read`, `orchestrate_wait`, `orchestrate_cancel`
  - `context_get`, `context_set`, `context_list`, `context_handoff`
- Inject `HYPERLATTICE_RUN_ID`, `HYPERLATTICE_WORKER_ID`, and `HYPERLATTICE_SOCKET` (or endpoint) into every spawned worker environment so child tools automatically resolve their run context.
- Keep existing keystroke/prompt fan-out available explicitly as `/broadcast` so existing workflows do not regress.

---

## Pillar 2: Dual-Driver Workers (Native CLIs + Hyperlattice Workers)

Support both **native external CLIs** and **Hyperlattice-native child workers** under the same worker interface, with seamless physical CLI access:

### 1. Structured-First + Native Attach (Claude Code, Codex, Devin, Cursor, Hyperlattice)
- Delegated turns run through the structured/headless path (`hyperlattice exec --session <id> --worktree --json`, ACP, Codex app-server, or provider CLI print/resume mode) so the orchestrator receives exact turn boundaries, exit codes, git diffs, and whatever token or cost usage that provider reports. See [Usage the orchestrator can record](#usage-the-orchestrator-can-record).
- `hyperlattice orchestrate attach <label>` launches the provider's physical CLI directly against the same underlying session (e.g., `claude --resume <id>`, `codex resume <id>`, `devin --cloud -r <id>`), then reconciles new turns back into `hl-engine` on exit.

### 2. Live PTY via `hl-mux` (Pi, agy, native interactive Claude/Codex/Devin)
- Hosts any arbitrary CLI inside a persistent `hl-mux` pane (`--driver pty --cmd "pi ..."` or `--cmd "claude ..."`).
- Supports `orchestrate send` (via `mux send`), `orchestrate read` (via `mux capture` + git diff), and `orchestrate attach` (via `mux attach`).
- Add pluggable status/idle detection (OSC / Program Status Protocol hooks + optional CLI-specific hooks + configurable idle heuristic) so the orchestrator can distinguish `Running`, `WaitingForApproval`, and `Idle` without brittle screen-scraping.

### 3. Hyperlattice-on-Hyperlattice Workers
- `--driver structured --provider hyperlattice` (or specifying any configured account slot) spawns child `hyperlattice exec` workers, letting one Hyperlattice lead coordinate multiple isolated Hyperlattice workers across different accounts, models, and worktrees. Quota bars follow the provider rules below.

### Usage the orchestrator can record

Account meters and per-turn totals come from different places. A worker status payload should carry only the fields that the provider returns.

| Provider | Plan quota in Accounts & usage | Tokens in the last 5 hours and 7 days | Per-turn usage on a structured worker |
| --- | --- | --- | --- |
| Codex | Short and long windows from `account/rateLimits/read` | Codex session logs | App-server `tokenUsage` |
| Devin | Daily and weekly windows from the Devin account status service | Not summed from local logs | Whatever the CLI reports on the turn |
| Claude | None. `claude auth status --json` returns identity only, so the meter stays empty | Claude project logs | Whatever the CLI reports on the turn |
| Cursor | None. `agent status --format json` and `agent about --format json` return email and plan only. The reader stores an empty window list, and the meter shows **Connected · no quota** | Not summed. `~/.cursor/acp-sessions` is imported as chat history and skipped by the spend scan | ACP `usage_update` when the agent sends `used`, `size`, `inputTokens`, `outputTokens`, or `cost` |

Cursor does show plan usage. Inside an interactive `agent` session, `/usage` shows included usage, on-demand spend, and the billing-cycle reset. The same numbers are on the Cursor web dashboard. Hyperlattice cannot poll either one. `agent status --format json` reports `isAuthenticated` and account identity. It does not report remaining quota, used percent, or a reset time. There is no documented JSON equivalent of Codex `account/rateLimits/read` or the Devin status service.

The orchestrator should treat a Cursor account with no quota windows as the current Cursor CLI, not as a failed usage read. Record per-turn tokens and cost when an ACP `usage_update` arrives. Leave the account meter empty until Cursor exposes plan usage outside the interactive `/usage` screen.

---

## Pillar 3: Cloud & Remote Worker Targets

### First-Class Devin Cloud Target
- Add a Devin Cloud worker backend in `crates/engine`:
  - Spawn via `devin --cloud -p` / `devin --cloud` (CLI auth) or Devin API v3 (`POST /v3/organizations/{org_id}/sessions`) when a service/personal token is configured.
  - Track cloud session ID, URL, status, and output as a normal Hyperlattice worker.
  - Support `orchestrate attach <label>` via `devin --cloud -r <session-id-or-url>` and optional `devin ssh <session-id-or-url>`.

### Named Remote Hosts & Mux Restore (`crates/mux`)
- Add a named remote host registry stored in Hyperlattice config:
  ```sh
  hyperlattice hosts add <name> ssh://user@host[:port][/addr:port]
  hyperlattice hosts ls [--json]
  hyperlattice hosts status <name>
  hyperlattice hosts remove <name>
  ```
- Allow `--host <name>` on `orchestrate spawn` and `mux` commands so remote dev boxes/VPS machines feel local.
- Persist mux session/window/pane metadata (labels, cwd, command, optional resume command) so restarting `hyperlattice-mux-server` can restore pane layout and optionally resume supported CLIs.

---

## Pillar 4: Shared Context Between Sessions ("Run Blackboard")

Provide structured, bounded shared memory across all sessions in an orchestration run (and optionally across a project) without dumping raw transcripts into worker context windows.

### Storage (`crates/core`, `crates/engine`)
- Store run context in SQLite (or atomic structured files) under the Hyperlattice data directory, keyed by `run_id` (with optional `project_id` scope):
  - **Run Brief:** goal, constraints, verification commands.
  - **Ownership Map:** worker label -> worktree path, branch, owned file globs (warn or block on overlapping edits).
  - **Handoff Records:** per-worker structured summary (`summary`, `changed_files`, `branch`, `verification_status`, `open_questions`, `updated_at`).
  - **Key-Value Facts:** arbitrary typed/markdown entries (`key`, `value`, `author_worker`, `version`, `updated_at`) for contracts, repro commands, PR URLs, decisions.

### CLI Surface
```sh
hyperlattice context brief [--run <id>] [--set <text>]
hyperlattice context set <key> <value> [--run <id>]
hyperlattice context get <key> [--run <id>] [--json]
hyperlattice context list [--run <id>] [--json]
hyperlattice context handoff --summary <text> [--files ...] [--status <ok|blocked|failed>]
hyperlattice context watch [--run <id>] [--json]
```

### Bounded Injection & Sync
- **On spawn:** inject a compact, size-bounded preamble (run goal, worker's assigned task & owned paths, list of available context keys, and instructions to query `hyperlattice context get` / MCP tools on demand).
- **On update:** publishing a key or handoff emits a `ContextUpdated` event to the orchestrator, which decides whether and how to notify sibling workers (pull-based by default, avoiding broadcast noise).

---

## Pillar 5: Streamlined Human UX & Progressive Disclosure

The terminal interface currently exposes ~20 slash commands and numerous multi-modifier key chords, creating high cognitive overhead. Separating the **human UX** from the **script/agent API** keeps the tool approachable without sacrificing power:

1. **Flags for agents & scripts; natural language for humans**
   - Keep detailed CLI flags (`orchestrate spawn --driver pty --worktree --owns ...`) for automation, CI, and the lead agent's tool calls.
   - Humans should be able to ask the lead agent in plain language (*"spin up 2 Claude Code workers and a Codex worker in separate worktrees"*) instead of memorizing orchestration flags.
2. **One universal entry point (`Ctrl+P` Command Palette) instead of 20+ `/` commands**
   - Trim top-level `/` autocomplete down to the ~5–6 daily-driver commands (e.g., `/new`, `/model`, `/diff`, `/attach`, `/worker`, `/quit`).
   - Move secondary/rare commands (`/statusline`, `/clipboard`, `/note`, `/export`, `/accounts`, `/grid`, `/broadcast`) into the fuzzy command palette with plain-English labels, one-line descriptions, and visible shortcut hints (keeping legacy `/` aliases working quietly for power users).
3. **Contextual action bar (3–4 hints max)**
   - Render only the actions relevant to the current focus/state (e.g., Idle: `Enter Send · Ctrl+P Actions · Tab Workers`; Worker focused: `a Attach · d Diff · x Cancel`; Approval pending: `y Approve · n Deny · a Attach`).
4. **Interactive pickers when arguments are omitted**
   - Running `hyperlattice orchestrate spawn` (or choosing *"Add worker"* in the palette) with no flags should open a short interactive picker (Provider -> Native CLI vs. Hyperlattice -> Worktree?) rather than dumping a wall of `--help` flags.
5. **Collapse overlapping concepts**
   - Unify `/spawn`, `/terminal`, `/grid`, `/orchestrate`, `/broadcast`, and `/cli` under three user-facing concepts: **Chat**, **Workers**, and **Attach**.

---

## Suggested Parallel Workstreams

Each workstream is scoped to minimize file overlap across workers:

1. **Workstream A — Core Orchestration & Context Schema (`crates/core`)**
   - Define `OrchestrationRunId`, `WorkerId`, `WorkerDriver`, `WorkerStatus`, `OrchestrationEvent`, and `SharedContext` / `HandoffRecord` types + serde/JSON schemas.
2. **Workstream B — Shared Context Store & CLI (`crates/engine`, `crates/tui` headless CLI)**
   - Implement SQLite-backed run/project blackboard, `hyperlattice context ...` subcommands, bounded preamble renderer, and `ContextUpdated` events.
3. **Workstream C — Orchestrator Engine, Dual Drivers & MCP Server (`crates/engine`, `crates/tui`)**
   - Implement worker manager supporting `structured` (`exec` + native `--resume` attach) and `pty` (`hl-mux`) drivers, `hyperlattice orchestrate ...` CLI, and `hyperlattice mcp-server` + agent skill.
4. **Workstream D — Devin Cloud Backend (`crates/engine`)**
   - Implement `devin --cloud` CLI / v3 API worker driver, status polling/streaming, and `attach` / `ssh` handoff.
5. **Workstream E — Named Remote Hosts, Status Protocol & Mux Restore (`crates/mux`)**
   - Implement `hyperlattice hosts ...`, structured pane status reporting/idle hooks, and server-restart session metadata persistence/restore.
6. **Workstream F — TUI Orchestrator View (`crates/tui`)**
   - Update TUI sidebar/split view to display orchestration runs, worker status badges (`running`, `waiting_for_approval`, `done`, `failed`), shared context inspector, and one-key attach/detach.
7. **Workstream G — Streamlined TUI UX & Progressive Disclosure (`crates/tui`)**
   - Trim top-level `/` menu to core verbs while keeping legacy aliases, elevate `Ctrl+P` palette with plain-English descriptions/hints, add state-aware contextual footer hints (3–4 actions max), and add interactive pickers for flagless `spawn`/worker creation.

---

## Verification Checklist (per workstream)

Before merging any implementation PR:
- `cargo fmt --all`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --no-fail-fast`
- Integration tests covering:
  - Spawning, waiting on, reading, and cancelling both `structured` and `pty` workers
  - Attaching to a worker's native CLI and reconciling session state
  - Shared context `set`/`get`/`handoff` across isolated workers with bounded preamble size
  - Remote host config resolution and Devin Cloud driver command/API construction
