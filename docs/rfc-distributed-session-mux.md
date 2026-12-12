# RFC: Distributed Session Management, Unified Daemon, and Cross-Machine Split-Screen Multiplexing

## Motivation

Hyperlattice already separates its core engine protocol (`EngineCommand` / `EngineEvent` in `crates/core/src/protocol.rs` behind `EngineHandle` in `crates/engine/src/lib.rs`) and ships a persistent client-server terminal multiplexer (`crates/mux`) with TCP and SSH transport.

Today, however:
- `hl-engine` runs in-process inside the TUI, so agent chat sessions are local to the machine where the TUI is running.
- TUI split-screen shell panes spawn local PTYs directly via `portable_pty::native_pty_system()` (`crates/tui/src/runtime.rs`) instead of going through `hl-mux`, so split panes cannot span machines or survive TUI restarts.
- `hl-mux` serves a single host at a time with no cross-machine discovery, multi-client coordination, or workload scheduling.

This RFC specifies how to evolve Hyperlattice into a **distributed session manager and cross-machine terminal multiplexer** over a private Tailscale mesh, so a user can:
1. Start or offload an agent thread or build terminal on a remote workbox or secondary laptop (for example, from a coffee shop).
2. Attach to and control the same live thread from multiple devices simultaneously, with sessions persisting across disconnects.
3. Explicitly hand off a thread (code + git state + conversation context) from one machine to another and continue iterating.
4. View and control panes from different machines side-by-side inside a single Hyperlattice split-screen window.

---

## Capability Matrix

| Capability | Design Choice |
| --- | --- |
| **Client-daemon architecture** | One `hyperlattice daemon` per machine owning both `hl-engine` and `hl-mux` over a single multiplexed endpoint. Local TUI uses the exact same protocol as remote TUIs. |
| **Remote PTY multiplexing** | Unified daemon hosts persistent `hl-mux` sessions/windows/panes; TUI split panes route through the mux layer instead of direct local `portable_pty`. |
| **Persistent sessions** | Agent turns and PTY processes run inside the host daemon and survive client disconnects, laptop sleep, and TUI restarts. |
| **Distributed session registry** | Host-authoritative federation (no replicated Raft/CRDT DB). Each daemon is the source of truth for its own `(node_id, session_id)` entries; clients merge reachable peers into one sidebar with a local read-only cache for offline nodes. |
| **Multi-client session attachment** | Multiple devices attach to the same live agent thread or PTY concurrently, with monotonic `event_seq` delta sync, atomic `RequestId` permission resolution, and an explicit PTY resize policy. |
| **Remote execution** | Spawn agent threads or shell panes on any reachable node (`--node <name>` or `auto`). |
| **Explicit thread handoff** | `/handoff <node>` snapshots git branch + uncommitted diff + conversation/native session context and resumes in a fresh worktree on the target machine. |
| **Distributed workload scheduling** | Constraint-based placement matching node capabilities (`os`, `arch`, `tags`, repos, signed-in accounts, live quota windows from `UsageState`, and concurrency headroom). |
| **Mesh networking** | Tailscale tailnet for private encrypted connectivity, peer discovery (`tailscale status --json` or `nodes.toml`), and peer identity via Tailscale LocalAPI `whois` (with SSH `ssh://` fallback). |
| **Session state synchronization** | Per-session monotonic event log (`event_seq: u64`) + `SyncFrom { session, after_seq }` catch-up for transcripts, metadata, and terminal snapshots. |

---

## Architecture Overview

```text
+-----------------------------------------------------------------------+
|                       Hyperlattice TUI / CLI                          |
|  Unified Sidebar: (node_id, session_id) across all reachable nodes    |
|  Split-Screen Grid: Pane 1 [laptop] | Pane 2 [workbox-2] | ...        |
+------------------------+---------------------------+------------------+
                         | Tailscale Mesh (WireGuard) |
            +------------+-------------+--------------+------------+
            |                          |                           |
            v                          v                           v
+-----------------------+  +-----------------------+  +-----------------------+
| hyperlattice daemon   |  | hyperlattice daemon   |  | hyperlattice daemon   |
| node: laptop          |  | node: workbox-2       |  | node: build-linux     |
| - hl-engine (agents)  |  | - hl-engine (agents)  |  | - hl-engine (agents)  |
| - hl-mux (PTY panes)  |  | - hl-mux (PTY panes)  |  | - hl-mux (PTY panes)  |
| - event_seq journal   |  | - event_seq journal   |  | - event_seq journal   |
| - capability beacon   |  | - capability beacon   |  | - capability beacon   |
+-----------------------+  +-----------------------+  +-----------------------+
```

---

## Pillar 1: Unified Per-Machine Daemon (`hl-engine` + `hl-mux`)

Running separate daemons with separate ports, tokens, and lifecycles on every machine creates operational friction. Instead, each machine runs one `hyperlattice daemon` process that hosts:

1. **Engine service (`hl-engine`)**: Accepts `EngineCommand` requests and fans out `EngineEvent` frames to all subscribed clients.
2. **Mux service (`hl-mux`)**: Manages persistent PTY sessions, windows, panes, terminal snapshots, and server-side automations.
3. **Single multiplexed wire protocol**: One authenticated connection per peer carries both engine RPC/event streams and mux PTY/snapshot frames.
4. **No local/remote divergence**: Starting `hyperlattice` locally auto-starts the local daemon (just as `hl-mux` does today) and connects to it over the same client abstraction used for remote nodes.

### Core Identifiers (`crates/core`)
- `NodeId` — stable identifier per daemon (persisted in the daemon data directory, paired with a human-friendly `NodeName`, e.g. `laptop`, `workbox-2`).
- `GlobalSessionId { node: NodeId, session: SessionId }` — globally addresses any agent session without collisions.
- `GlobalPaneId { node: NodeId, pane: PaneId }` — globally addresses any PTY pane.

---

## Pillar 2: Host-Authoritative Federated Registry & Sync

A distributed consensus database (Raft/CRDTs) is unnecessary for 2–20 personal or team machines and introduces split-brain edge cases when laptops sleep or roam across networks.

### Ownership & Discovery
- Each daemon is the **sole authoritative owner** of the sessions and panes it hosts.
- Clients discover peers from:
  1. Tailscale peer list (`tailscale status --json`, filtered by an optional tag such as `tag:hyperlattice`).
  2. Explicit static entries in `nodes.toml` (supporting both Tailscale IPs/MagicDNS names and `ssh://` endpoints).
- The TUI maintains persistent connections to reachable daemons, subscribes to lightweight session-metadata streams, and merges them into one sidebar grouped or badged by node.
- Metadata and recent transcripts are cached locally so sessions on sleeping/offline machines remain browsable in read-only mode until the peer comes back online.

### Delta Synchronization
- Every session maintains a monotonic `event_seq: u64` persisted in the daemon's session journal.
- On reconnect (e.g., laptop waking up at a coffee shop), clients send `SyncFrom { session, after_seq }` and receive only missed `EngineEvent`s rather than re-fetching the entire transcript.
- Terminal panes continue using `hl-mux`'s incremental snapshot stream on attach/reconnect.

---

## Pillar 3: Multi-Client Concurrency Semantics

When two or more devices attach to the same live agent thread or PTY pane simultaneously, the daemon enforces deterministic coordination:

1. **Atomic permission & question resolution**: Tool approval prompts and agent questions carry a `RequestId`. All attached clients display the prompt; the first valid decision accepted by the daemon wins, transitions the request to resolved, and broadcasts a `RequestResolved { request_id }` event that immediately dismisses the prompt on every other client.
2. **Turn contention**: Submitting a prompt while another client's turn is active follows Hyperlattice's existing queue/steer semantics (`Tab` to queue, explicit steer to interrupt), broadcast to all attached clients so every viewer sees the updated queue immediately.
3. **PTY resize policy**: Configurable per mux session with a sensible default:
   - `active-client` (default): pane follows the viewport of the most recently active attached client.
   - `smallest`: pane fits the smallest attached client (classic `tmux` behavior) to prevent clipping.
   - `fixed`: explicit dimensions set by `mux resize`.

---

## Pillar 4: Remote Attach vs. Explicit Thread Handoff (`/handoff <node>`)

Remote control and thread migration are distinct workflows and are modeled separately:

1. **Remote attach (default, instant)**: The thread remains running on `workbox-2`; you attach, read output, approve tools, and send prompts from `laptop` with zero state transfer.
2. **Explicit thread handoff (`/handoff <node>`)**: Moves an active coding thread from Machine A to Machine B while preserving full working context:
   - **Workspace snapshot**: Captures the repository remote URL, current branch/commit, and any uncommitted + untracked changes as a portable git bundle / ephemeral patch.
   - **Conversation & provider state**: Transfers the Hyperlattice transcript, session goal/notes, and—when the provider supports portable session files—the native session payload; otherwise seeds the target session via `ImportSession` with a bounded structured handoff summary.
   - **Target resume**: The target daemon creates a fresh Git worktree from the snapshot, applies the dirty diff, restores the session context, and marks the source session as handed off (linking to the new `(target_node, session_id)`).
   - **Non-goal**: Live OS processes (running dev servers, active tool subprocesses) are not checkpoint-migrated; handoff waits for the current turn to settle or requires confirmation before cancelling an in-flight turn.

---

## Pillar 5: Constraint-Based Distributed Workload Scheduling

Coding agents are environment-bound: blindly placing a build thread on an idle machine fails if that machine lacks the repository, OS toolchain, GPU, secrets, or provider quota.

### Node Capability & Load Advertisement
Each daemon periodically publishes a compact `NodeStatus`:
- `node_id`, `name`, `os`, `arch`, user-configured `tags` (e.g. `gpu`, `macos`, `heavy`, `docker`)
- Known local project repos / git remote URLs
- Signed-in agent accounts and live quota headroom (reusing Hyperlattice's existing `UsageState` windows)
- `active_turns`, `max_concurrency`, CPU/memory load

### Placement Rules
- Users and scripts can pin a host explicitly (`--node workbox-2`) or request automatic placement (`--node auto --require tag:linux --require repo:hyperlattice`).
- The scheduler filters online nodes by hard constraints (required tags, OS, repo availability, required provider account), then scores candidates by available account quota headroom and lowest `active_turns / max_concurrency`.

---

## Pillar 6: Cross-Machine Split-Screen Terminals & TUI UX

A single Hyperlattice TUI window can host split panes backed by different machines simultaneously (e.g., left pane on `laptop`, right pane on `workbox-2`).

### Unifying TUI Shell Panes onto `hl-mux`
- Replace direct `portable_pty::native_pty_system()` ownership in `crates/tui/src/runtime.rs` with a daemon-backed pane client (`GlobalPaneId { node, pane }`).
- Local split shells talk to the local daemon; remote split shells talk to the target node's daemon using the exact same rendering, input, and resize path.
- Existing split commands (`/spawn`, `/grid`, `/orchestrate`, `/broadcast`) gain an optional `--node <name|auto>` selector, enabling cross-machine grids and cross-machine fan-out inside one terminal window.

### Cross-Machine Split UX Details
1. **Per-pane node badge on every header/border**: Every split pane (chat or terminal) displays its host badge (e.g. `[laptop]` vs `[workbox-2]`, with distinct accent styling for remote hosts) so the user can tell at a glance which machine will execute the next keystroke or destructive command.
2. **Per-pane connection & reconnect state**: Network interruptions are isolated per node. If `workbox-2` drops off Wi-Fi or sleeps, only panes owned by `workbox-2` display a non-blocking `reconnecting…` status banner and dim their border, while panes on `laptop` and other online nodes remain fully interactive. When the peer returns, affected panes automatically re-sync via `SyncFrom` / mux snapshot refresh.
3. **Seamless cross-pane copy/paste**: Because the TUI owns the focused pane's selection and input routing, copying text from a local pane and pasting into a remote pane (or vice versa) works directly through the TUI and shared clipboard history without requiring manual SSH clipboard transfers.

---

## Pillar 7: Transport Security & Authentication

- **Tailscale (primary)**: WireGuard encrypts all daemon traffic end-to-end. Daemons bind to their Tailscale interface (`100.x.y.z` / `fd7a:...`) and authenticate connecting peers via Tailscale LocalAPI `whois` (verifying the peer belongs to the same tailnet / allowed ACL identity), removing the need to copy static bearer tokens between machines.
- **SSH tunnel (fallback)**: Retain `ssh://[user@]host[:port][/remote]` transport for machines outside the tailnet.
- **Loopback / token auth**: Preserve token authentication for local loopback connections and explicit non-Tailscale private-network setups.

---

## Suggested Implementation Phases / Workstreams

1. **Workstream A — Core Distributed Types & Protocol (`crates/core`)**
   - Add `NodeId`, `NodeName`, `GlobalSessionId`, `GlobalPaneId`, `NodeStatus`, `NodeCapabilities`, `SyncFrom`, and `event_seq` / `RequestResolved` protocol envelopes.
2. **Workstream B — Unified Daemon (`crates/mux`, `crates/engine`, `crates/tui`)**
   - Combine `hl-engine` and `hl-mux` into `hyperlattice daemon` over a single multiplexed transport, add per-session `event_seq` journal + reconnect replay, atomic permission resolution, and multi-client PTY resize policy.
3. **Workstream C — Tailscale Discovery & Peer Auth (`crates/mux` / daemon)**
   - Add `tailscale status --json` discovery, `nodes.toml` config, Tailscale LocalAPI `whois` peer verification, and SSH fallback.
4. **Workstream D — Multi-Node TUI Federation & Cross-Machine Split Panes (`crates/tui`)**
   - Migrate TUI split shell panes off direct `portable_pty` onto the daemon mux client, merge multi-node sessions into the sidebar with offline read-only caching, and add per-pane node badges, per-pane `reconnecting…` overlays, and seamless cross-pane copy/paste.
5. **Workstream E — Explicit Thread Handoff (`crates/engine`, `crates/tui`)**
   - Implement `/handoff <node>` (git branch + dirty diff bundle + transcript/context transfer + target worktree resume).
6. **Workstream F — Constraint-Based Scheduler (`crates/engine`, `crates/tui`)**
   - Implement capability/load/quota advertisement and `--node auto` constraint matching.

---

## Verification Checklist (per workstream)

Before merging any implementation PR:
- `cargo fmt --all`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --no-fail-fast`
- Integration tests covering:
  - Multi-client attach to the same daemon session with atomic `RequestId` permission resolution and `event_seq` reconnect replay
  - Cross-machine split-screen TUI state: mixed local + remote panes, per-pane node badge rendering, isolated `reconnecting…` state on peer disconnect, and cross-pane copy/paste routing
  - `/handoff <node>` preserving committed + uncommitted git state and session context into a fresh target worktree
  - Constraint-based node placement respecting tags, OS, repo availability, and `UsageState` quota headroom
