# Hyperlattice

Hyperlattice puts your Codex, Claude Code, Devin, and Cursor chats in one terminal. Open chats from your signed-in accounts, read their history, and send new prompts. Replies stream into the chat. Usage appears in the sidebar.

## Install

Install with Rust 1.95 or newer.

```sh
cargo install --locked --git https://github.com/hyperlattice/hyperlattice.git hyperlattice
```

From an existing clone, run `cargo install --locked --path crates/tui` instead.

The installers fetch GitHub release archives with `gh` and verify their checksums. The shell installer can build from source if an archive is unavailable.

| Platform | Installer |
| --- | --- |
| macOS and Linux | `sh scripts/install.sh` |
| Windows PowerShell | `.\scripts\install.ps1` |

## Start a chat

```sh
hyperlattice
hyperlattice setup
hyperlattice --engine fake
```

Run Hyperlattice from your project folder to start a chat there. Use `hyperlattice setup` to connect your first account or `hyperlattice --engine fake` to try sample chats.

Pick a chat in the sidebar to reopen it. Press `Enter` to send a prompt or `Alt+Enter` to add a line. Type `/cli` to switch to the agent's own CLI. When you exit it, Hyperlattice reloads the chat.

| Shortcut | Action |
| --- | --- |
| `?` on an empty prompt | Show keyboard shortcuts |
| `/` | List chat commands |
| `Ctrl+P` | Find chats, projects, and commands |
| `/accounts` | Connect accounts and check usage |
| `/resume-at-reset` | Retry a usage-limited chat when its quota resets |
| `/diff` | Review staged, unstaged, and untracked Git changes |
| `/pr-status` | Show, inspect checks, approve, merge, or auto-merge the linked pull request |
| `/spawn [command]` | Open a shell or agent in a split pane |
| `/clipboard` | Search and paste from local clipboard history |
| `/quit` | Exit Hyperlattice |

Chat transcripts support Markdown tables, LaTeX math, and Mermaid diagrams.

Use `/move-up` and `/move-down` to reorder chats. The order survives restarts. Use `/reset-order` to restore the default ordering.

For linked GitHub pull requests, `/pr-approve-head` approves the current commit. Use `/pr-merge-pinned` to select a merge method and check that the head is still the commit you reviewed.

## Use the CLI

Run `hyperlattice --help` for the command list or `hyperlattice <command> --help` for its options.

| Task | Example |
| --- | --- |
| Search imported chats | `hyperlattice sessions --search "build error" --snippets` |
| Open the most recent chat | `hyperlattice open @last` |
| Archive a chat | `hyperlattice archive @last` |
| Export a transcript | `hyperlattice export @last transcript.md` |
| Export transcripts to a folder | `hyperlattice export-all transcripts` |
| Run a prompt from a script | `hyperlattice exec --json "Summarize this repository"` |
| Run a prompt when files change | `hyperlattice watch src "Review the changed files"` |
| Check account limits and token use | `hyperlattice usage --spend` |

Export supports Markdown, HTML, and JSON Lines. Use `-` as the output path to write to standard output. The `delete` command removes a chat from Hyperlattice and preserves the agent's own history.

The automation scheduler runs prompts in the background. Start it after adding a job.

```sh
hyperlattice automation add nightly-review "Check for regressions" --every 24h --worktree
hyperlattice automation start
hyperlattice automation ls
```

By default each run starts a fresh chat. Add `--continue-session` when later runs should resume the first chat the automation created, preserving its conversation context. With `--worktree`, the first run creates the isolated worktree and later continued runs reuse it; archiving or deleting that chat makes later runs fail until the automation is recreated.

The equivalent option is `--session-mode continue`. Use `--session-mode fresh` for a new chat on each run.

Use `--gate` to check a shell command in the automation directory before each scheduled run. A nonzero exit or a 60-second timeout skips the run. Manual runs bypass the gate. Use `--pool` and `--pool-limit` to limit concurrent runs across related jobs.

```sh
hyperlattice automation add dirty-review "Review uncommitted changes" --every 30m --gate 'test -n "$(git status --porcelain)"' --pool reviews --pool-limit 2
```

Use `--after` instead of `--every` to run an automation after another automation succeeds. The trigger is stored, so a chained run still starts after the scheduler restarts; a new success by the parent can trigger the chain again.

```sh
hyperlattice automation add review-fix "Fix the review findings" --after nightly-review --worktree
```

## Worktree setup scripts

A project can prepare new worktree chats with one setup script in `.hyperlattice.toml`. Hyperlattice reads the file in the original project root, so it does not need to be committed to the branch, and runs the command inside the new worktree.

```toml
[scripts.setup]
command = "cargo fetch"
run_on_worktree_create = true
async = false
timeout_secs = 600
```

Because the command comes from the project, Hyperlattice does not run it until you trust that exact command on this machine:

```sh
hyperlattice trust-worktree-setup
```

The trust record is stored in Git's local metadata rather than in the repository. Changing the command requires trusting it again. Only trust projects whose setup you are willing to run; a command can use other files from the project.

`async` defaults to `true`, allowing the agent and prompts to start while setup runs. Set it to `false` to make the agent and queued prompts wait; a failing blocking setup marks the chat failed instead. Setup output is written to a private per-chat log, and the script receives `HYPERLATTICE_WORKTREE_PATH` and `HYPERLATTICE_PROJECT_ROOT`.

## Agent orchestration

Use `orchestrate` to run and inspect several agents from the command line. Workers continue after the command exits. Give each worker a worktree when it needs to edit files independently.

```sh
hyperlattice orchestrate init --name refactor --goal "Split the storage migration"
hyperlattice orchestrate spawn schema --prompt "Update the schema" --worktree --owns 'crates/core/**'
hyperlattice orchestrate configure schema --provider codex --model codex-large --effort high
hyperlattice orchestrate read schema --tail 20
```

`orchestrate configure` changes the provider, account, model, or effort used by future prompts. If the worker already has a chat on another account, the next prompt continues that work in a replacement chat linked to the earlier one.

Workers can also be placed on the best federated daemon node. Constraints are repeatable or comma-separated (`--constraint` is an alias) and can match tags, repositories, OS/architecture, providers, exact accounts, and minimum quota headroom. Repeated `repo:` constraints are cumulative when a workload needs multiple checkouts. Automatic placement includes an explicit structured worker `--provider` as a provider constraint and an explicit `--account` as an exact account constraint:

```sh
hyperlattice orchestrate spawn build \
  --provider codex \
  --node auto \
  --constraint tag:linux,repo:hyperlattice,quota:20 \
  --prompt "Build the workspace"
```

## Worktree checkouts

Repositories can commit checkout defaults in `.hyperlattice.toml`:

```toml
[worktree]
# "none" (default), "top-level", or "recursive".
submodules = "top-level"
# Optional repository-relative file containing non-cone git sparse-checkout patterns.
sparse_patterns_path = ".hyperlattice-sparse-checkout"
```

Sparse patterns are read from the commit used to create the worktree and require Git 2.35 or newer. Full and sparse checkouts use Git's parallel checkout workers by default (`checkout.workers=0` with a parallelism threshold of 250 files); repository or user Git configuration for `checkout.workers` and `checkout.thresholdForParallelism` is honored. Submodule checkout is opt-in because creating a worktree is synchronous; use `"none"` for the fastest setup, `"top-level"` to omit nested submodules, or `"recursive"` when nested submodule contents are required. In a sparse checkout, only submodules whose path or directory contents are included by the patterns are initialized.

Portable handoff restoration intentionally uses a complete checkout without initializing submodules. A handoff must be able to apply transferred edits to any tracked file, and bundled `.gitmodules` network locations are not contacted implicitly.
## Control Hyperlattice through MCP

`hyperlattice mcp-server` serves newline-delimited MCP JSON-RPC over standard input and output. Configure an MCP-capable agent or client to launch it as a local stdio server. Use the same `--home`, `--config-dir`, or `--data-dir` options as the Hyperlattice instance whose sessions and workers it should control.

The server exposes tools for searching and reading imported sessions, creating orchestration runs, starting and messaging background workers, reading worker output or diffs, waiting for completion, cancelling work, and reading orchestration events. Workers use the existing orchestration store, so they continue after individual tool calls return and remain visible to `hyperlattice orchestrate` and the TUI.

```sh
hyperlattice mcp-server
hyperlattice --home /path/to/isolated-home mcp-server
```

The protocol stream is machine-readable only. Do not wrap the command in a shell script that writes extra output to standard output.

## Distributed engine daemon

Run the engine as a daemon to keep chats going across clients and machines. Clients reconnect without losing events, and `/handoff <node>` moves an idle chat to another node. When several clients share a session, permission and question prompts are resolved atomically: the first valid answer wins and every client converges on that decision.

```sh
hyperlattice daemon start --tag linux --max-concurrency 8
hyperlattice daemon connect --node builder
hyperlattice daemon place --provider codex
hyperlattice daemon place --constraint tag:linux,repo:hyperlattice,quota:20
hyperlattice exec "Build the workspace" --account codex-alt --node auto
```

Automatic `exec` placement includes the requested provider or exact account as a placement constraint. Placement probes connected peers immediately before scoring so decisions use current capacity, quota, and system load rather than only the background watcher snapshot. Capacity probes use a lightweight one-shot handshake that omits recent session summaries, reducing network payload and avoiding summary serialization and persistent client machinery on busy remote daemons. Background peer watchers use the same lightweight probe and refetch detailed session summaries only when the remote session-summary version changes. Provider-wide selections use the signed-in remote account with the most observed quota headroom, and `daemon place` reports that account in its score explanation. Signed-out accounts are not advertised as placement capacity; unavailable quota remains unknown rather than being treated as observed exhaustion. Equally scored automatic worker placements use random tie-breaks so concurrent launches spread across suitable nodes instead of always choosing the first node name. Short-lived placement leases account for newly selected workloads until their sessions appear in fresh node load, preventing batches from piling onto one node. Lease files are published atomically, and scan, selection, and write are serialized across local placement processes. Because leases are advisory and controller-local, persistence failures only reduce spreading while fresh remote load remains authoritative. Remote `exec` runs identify the connected node in terminal output and `turn_started` JSON. Repository constraints match project names as well as `owner/repo` identities learned from git remotes. `--max-concurrency` controls how many scheduling slots a daemon advertises instead of the default CPU-derived capacity. Use `hyperlattice daemon --help` to see commands for peers, discovery, and handoff.

Portable handoffs can also move the workspace state. In the TUI, `/handoff local` creates a fresh macOS worktree containing the current commit, dirty tracked files and untracked files, then imports the bounded transcript and provider-native checkpoint into a replacement chat. `/handoff <ssh-host>` sends the same package to a registered SSH node. The optimized `hl-handoff` binary is installed alongside `hyperlattice` for lower-level automation:

```sh
hl-handoff create ./repo ./session.hlhandoff --transcript ./transcript.jsonl
hl-handoff restore ./session.hlhandoff ./restored-worktree
hl-handoff inspect ./session.hlhandoff
```

The compatibility form `hyperlattice handoff <command>` remains available.

## Terminal multiplexor

The mux server keeps terminal programs running after you detach. Create a session, run a command in a split, and attach to it from another terminal.

```sh
hyperlattice mux new build
hyperlattice mux run -s build --split=right -- make
hyperlattice mux attach build
```

In the attach view, press `Ctrl+B` followed by `d` to detach, `c` to open a window, or `z` to zoom a pane. Use `hyperlattice mux --help` to see commands for windows, panes, and the server.

If two terminals share a session, pin its layout size to stop attaches and window
resizes from resizing the shared panes. If a viewer is too small, it shows the
required size instead of clipping the display or sending unseen keystrokes. The setting survives mux server restarts.
It does not prevent an explicit per-pane resize.

```sh
hyperlattice mux viewport build --cols 100 --rows 30
hyperlattice mux viewport build --json
hyperlattice mux viewport build --follow-client
```

Register an SSH host once and use its name in mux commands or with `/spawn --node builder`.

```sh
hyperlattice hosts add builder ssh://builder@example.com/127.0.0.1:7411
hyperlattice mux --host builder ls
```

For a Tailscale mesh, discover peers, register them for tokenless whois-authenticated access, and inspect their live mux status.

```sh
hyperlattice hosts discover
hyperlattice hosts discover --add
hyperlattice hosts discover --cached
hyperlattice hosts discover --cache-max-age 5m
hyperlattice nodes
```

Discovered registrations use `tcp://<tailscale-ip>:7411`; the remote daemon must enable Tailscale whois authentication. Node probe and federated-session results use compressed owner-only binary caches so offline inspection remains fast with `hyperlattice nodes --cached`; legacy JSON probe caches are imported once. Repeat inspection can use `hyperlattice hosts discover --cached`, which reads an owner-only binary cache instead of invoking Tailscale and reports its capture age; `--cache-max-age 5m` reuses the cache only while it is fresh and otherwise refreshes it.

Static and mesh-wide node settings can be declared in `nodes.toml`. `hyperlattice nodes init` writes an annotated owner-only template, `nodes validate` checks the schema without contacting any machine, and `nodes ls` lists configured entries without probing them. Token values are never stored in the file; token-authenticated entries name an environment variable with `token_env` instead.

`hyperlattice nodes` probes local, static, registered, and automatically discovered Tailscale nodes together. When `[discovery].tailscale` is enabled, fresh Tailscale results are reused for `cache_seconds` and each candidate is probed with a lightweight node-status request rather than a detailed session catalog. Long-lived probe loops reuse mux connections. Configured and normalized Tailscale tags are merged into live node identity for display and constraint matching, while offline static rows fall back to their declared tags and platform. Speculative discovered candidates that do not answer are hidden from the human table by default; use `--all` to show them, `--json` for complete machine-readable results, `--strict` to fail on offline nodes, or `--watch` for a continuously refreshed table (`--interval` controls the watch cadence). The human table starts with online/capacity totals, reports active/total pane counts when available, and omits detail columns that have no values, keeping sparse or mostly offline output compact.

The same static, registered, and freshly discovered nodes can be selected interactively with `/spawn --node <name>`. `/spawn --node auto` probes eligible remote nodes concurrently and picks the least-loaded lowest-latency candidate. When the compact node probe cache written by `hyperlattice nodes` or `hyperlattice hosts sessions` is complete and less than five minutes old, automatic selection incrementally scans those fresh probes without materializing the full cache, connects only to the selected host, revalidates that host before use, and labels the result as a cached probe; missing, stale, or incomplete entries fall back to live fan-out probing. `--require tag:<tag>`, `--require repo:<repo>`, `--require provider:<provider>`, `--require os:<os>`, and `--require arch:<arch>` narrow automatic placement; declared `max_concurrency` makes a saturated node ineligible. Explicitly configured nodes win ties over speculative Tailscale candidates.

```toml
version = 1

[discovery]
tailscale = true
port = 7411
cache_seconds = 15
probe_timeout_ms = 1000

[[nodes]]
name = "builder"
endpoint = "tcp://100.64.0.20:7411"
auth = "tailscale"
tags = ["linux", "gpu"]
repositories = ["hyperlattice/hyperlattice"]
providers = ["codex"]
max_concurrency = 8
```

## Settings

Use `--home <absolute-folder>` to run with separate config and data. Edit `keybindings.toml` in the config directory to change shortcuts.

To move keybindings, preferences, and themes to another machine, run `hyperlattice export-settings settings.json`, copy the file, and run `hyperlattice import-settings settings.json`. The export omits account profiles and credentials.

## Release downloads

The **Release downloads** GitHub Actions workflow reports binary archive downloads by release and platform. To get the same counts locally, use Python 3 and an authenticated GitHub CLI.

```sh
python scripts/release-downloads.py --json
```
