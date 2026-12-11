# Hyperlattice

Hyperlattice is a terminal hub for coding agents. It lists your real Codex, Claude Code, Devin and Cursor chats in one sidebar, shows each chat's history, and tracks usage for every signed-in account, including Alt accounts.

When you send a message, Hyperlattice runs that account's agent in the background and streams the reply into the chat. Type `/cli` to open the chat in the agent's own CLI instead. When you exit the CLI, you come back and the chat shows the new turns.

## Run

Hyperlattice's repository is private, so install through GitHub CLI. Install `gh`, run `gh auth login` once, then install the current release on macOS or Linux with one command:

```sh
gh api repos/hyperlattice/hyperlattice-cli/contents/scripts/install.sh --header 'Accept: application/vnd.github.raw' | sh
```

On Windows, run PowerShell and install with:

```powershell
iex (gh api repos/hyperlattice/hyperlattice-cli/contents/scripts/install.ps1 --header 'Accept: application/vnd.github.raw' | Out-String)
```

The installer authenticates release downloads with GitHub CLI, picks the correct build for your machine, verifies its checksum, installs Hyperlattice for your user, and adds a marked PATH entry to your shell profile when needed. Rerun the installer to update. If no prebuilt release exists for your machine, the macOS and Linux installer falls back to building with Cargo through your GitHub credentials.

On macOS and Linux, the installer accepts `--version`, `--install-dir`, `--repo`, `--release-base` and `--no-path`; run it with `--help` for details. Because the installer is piped into the shell, pass options after `sh -s --`, for example `gh api repos/hyperlattice/hyperlattice-cli/contents/scripts/install.sh --header 'Accept: application/vnd.github.raw' | sh -s -- --install-dir "$HOME/bin"`. The Windows installer accepts matching parameters, including `-NoPath`. The same settings remain available through `HYPERLATTICE_VERSION`, `HYPERLATTICE_INSTALL_DIR`, `HYPERLATTICE_REPO`, `HYPERLATTICE_RELEASE_BASE` and `HYPERLATTICE_NO_PATH=1`.

To build from source instead, install Rust 1.95 or newer and run this from the repository root:

```sh
cargo install --locked --path crates/tui
```

With Hyperlattice on your `PATH`, start it from any directory in an interactive terminal.

```sh
hyperlattice
```

To launch a development build from the repository root, use Cargo.

```sh
cargo run -p hyperlattice
```

Hyperlattice opens a new chat in the folder you start it from. If that folder is a system folder, such as `C:\Windows\System32` or a drive root, it opens your home folder instead and says so.

On a new machine, Hyperlattice starts the setup wizard when no signed-in agent account is found. It shows where Hyperlattice keeps its per-user config and data, checks the Codex, Claude Code, Devin and Cursor CLIs, prints the right install command for your operating system, and can start the official sign-in flow for your first account.

```sh
hyperlattice setup
```

When no agent CLI is present, the wizard can install them interactively. Use `hyperlattice setup --install` to run the official installers without that prompt.

Use `hyperlattice setup --json` for machine-readable diagnostics in bootstrap scripts.

Use `hyperlattice setup --check` for the same diagnostics without prompts, and add `--strict` when automation should fail unless an agent CLI and signed-in account are ready.

Optional shell completions are available with `hyperlattice completion bash` (or `zsh`, `fish`, `powershell`, `elvish`); save the output in your shell's completion directory. Bash, fish and zsh users can install them automatically with `hyperlattice completion bash --install`, `hyperlattice completion fish --install` or `hyperlattice completion zsh --install`.

Pick an earlier chat in the sidebar to read it, or type a message and press `Enter` to continue it in its CLI. Press `?` on an empty prompt to see every shortcut. Use `/quit` to leave.

Hyperlattice imports the 200 most recent chats from each store:

| Agent | Store |
| --- | --- |
| Codex | `sessions/` in each account's Codex home, such as `~/.codex` and `~/.codex-alt` |
| Claude Code | `~/.claude/projects` |
| Devin | `sessions.db` in the Devin CLI data folder |
| Cursor | `~/.cursor/acp-sessions` |

`hyperlattice --engine fake` runs the demo engine with sample chats instead.

List imported chats without opening the interface, newest first:

```sh
hyperlattice sessions
hyperlattice sessions --json
```

The plain output is tab-separated: session id, account slug, then title. `--json` prints one object per line with the id, title, account, provider, project id/name/root, folder, branch, update time, and archive state. Add `--archived` to include archived chats. Use `--account <slug-or-provider>` to list only chats owned by one account or provider, and `--project <name-id-or-folder>` to list chats in one project. `--search <text>` case-insensitively searches transcript contents concurrently (`--jobs 1..32`, default 8) and includes a match count in JSON rows. Add `--snippets` to include the matching transcript context as a fourth plain-output column and as JSON `snippet`/`title_match` fields. Use `--since <rfc3339-or-age>` for incremental syncs (`30m`, `24h`, or `7d`) and `--limit <count>` to cap output.

Open one imported chat directly in the interactive interface with `hyperlattice open <session-id-or-unique-title>` (or `hyperlattice resume <session-id-or-unique-title>`). Use `@last` to open the most recently updated chat; an unknown or ambiguous selector starts the interface without creating a replacement chat. The plain output is tab-separated: session id, account slug, then title. `--json` prints one object per line with the id, title, account, provider, project id/name/root, folder, branch, update time, and archive state. Add `--archived` to include archived chats. Use `--account <slug-or-provider>` to list only chats owned by one account or provider, and `--project <name-id-or-folder>` to list chats in one project. `--search <text>` case-insensitively searches transcript contents concurrently (`--jobs 1..32`, default 8) and includes a match count in JSON rows. Use `--since <rfc3339-or-age>` for incremental syncs (`30m`, `24h`, or `7d`) and `--limit <count>` to cap output. Scripts can hide or restore chats with `hyperlattice archive <session-id>` and `hyperlattice unarchive <session-id>`; both accept `@last` for the most recently updated chat in the matching state.

Export a chat without opening the interface:

```sh
hyperlattice export <session-id> transcript.md
hyperlattice export <session-id> transcript.html
hyperlattice export <session-id> transcript.jsonl
hyperlattice export <session-id> -  # Markdown on standard output
```

The output extension selects Markdown, HTML, or JSON Lines, matching the interactive `/export` command. Use `@last` instead of a session id to export the most recently updated chat. Add `--format markdown`, `--format html`, or `--format jsonl` to override the extension, especially when writing to standard output.

Export every non-archived chat into a folder with `hyperlattice export-all <folder>`, or list session ids after the folder to export only those chats (including archived chats selected explicitly). It loads up to eight transcripts at a time by default (`--jobs` adjusts the limit), names files from the title and session id, and prints tab-separated `session id`/`path` rows; add `--json` for machine-readable rows, `--format html` or `--format jsonl` for another format, `--archived` to include archived chats, `--since`/`--limit` for incremental backups, and `--account` or `--project` to filter by the same case-insensitive account/provider and project/id/folder selectors as `hyperlattice sessions`.

Run a prompt automatically whenever files change:

```sh
hyperlattice watch src "Review the changed files" --once
hyperlattice watch . "Run focused tests for these changes:
{paths}"
```

The watcher ignores `.git`, `target`, `node_modules`, and similar generated directories unless `--include-generated` is passed, supports additional `--ignore <glob>` filters, and debounces bursts with `--debounce-ms`, and appends the changed file list to the prompt (or substitutes `{paths}`). Prompts run one at a time; changes made while a prompt is running are queued for the next run. Use `--session` to continue the same session, `--timeout` to bound each run, and `--json` for machine-readable events.

Run one prompt without opening the interface, for scripts or CI-like automation:

```sh
hyperlattice exec --timeout 300 "summarize this repository"
cat prompt.md | hyperlattice exec -
```

The command prints only the assistant's text, uses the current folder as the project, and defaults to the agent's automatic workspace permission mode. Use `-` as the prompt to read it from standard input, or `--output-last-message answer.md` to save the final reply. Use `--account`, `--cwd`, `--model`, `--effort`, `--permission read-only`, or `--permission full-access` to override the run. Add `--worktree` to run in a new Git worktree, optionally with `--branch <name>`. Add `--json` to print only newline-delimited JSON on standard output: a `turn_started` line with session metadata, one `agent` line per agent event, and a final `result` line with `success`, `response`, `session`, `error` and token/cost `usage` when the agent reports it. Pass that session id back with `--session <uuid>` to continue the same chat instead of creating a new one; repeat `--session` to run the same prompt sequentially across several existing chats, with one JSON result per target; add `--jobs <n>` with `--json` to run up to `n` targets concurrently. Use `--last` to continue the most recent chat, or use `--fork <uuid>` to branch a copy of an existing chat. Repeat `--image <path>` or `--file <path>` to attach inputs to the prompt. The exit code is nonzero when the run fails.

Recurring prompt automations build on `exec` and run in a background scheduler:

```sh
hyperlattice automation add nightly-review "review the repository for regressions" --every 24h --worktree
hyperlattice automation start
hyperlattice automation ls
hyperlattice automation run nightly-review
hyperlattice automation log nightly-review --lines 50
```

`automation add` accepts the same execution controls as one-shot runs, including `--cwd`, `--account`, `--model`, `--effort`, `--permission`, `--timeout`, `--worktree`, and `--branch`; use `-` as the prompt to read it from standard input. The scheduler stores automation definitions and run state in `automations.toml` under the Hyperlattice data directory, writes newline-delimited run logs under `automation-logs`, and avoids overlapping runs of the same automation. `automation enable`, `disable`, `remove`, `status`, `stop`, `log`, and foreground `daemon` cover lifecycle management.

In assistant replies, wrap inline math in `$...$` or `\(...\)` and a standalone equation in `$$...$$` or
`\[...\]`. A standalone equation may span several lines. For example,
`$\alpha_i^2$` displays as αᵢ² and `$e^x$` as eˣ. The transcript draws Greek letters, operators, arrows,
`\mathbb` and `\mathcal` letters, accents, `\frac`, `\sqrt`, `\left`/`\right` and matrix, `cases` and `aligned`
environments with terminal characters. Scripts use Unicode superscripts and subscripts. A script with a
character Unicode lacks is written out, so `$e^{i\pi}$` displays as e^(iπ). Standalone equations stack fractions,
matrices and radicals over several rows, and fall back to one line when they are wider than the pane. Inline
`$...$` text that does not look like math, such as `$5/$10`, stays as typed. Expressions with unsupported notation
stay visible as LaTeX source.

Assistant replies can also draw Mermaid diagrams. Use a Markdown fence labeled `mermaid` and start with
`flowchart LR`, `flowchart TD`, `flowchart TB`, `sequenceDiagram`, `stateDiagram`, `pie`, `mindmap`, or
`xychart-beta`. Connect flowchart node IDs with `-->`, label edges with `-->|text|` or `-- text -->`, and add
node labels in `[]`, `()` or `{}`. Straight chains are drawn as boxes, branching graphs as trees, sequence
diagrams as participant lanes, state machines as transition graphs, pie slices as fitted bar charts, mindmaps as
Unicode trees, and XY charts as vertical or horizontal terminal plots. Styling lines are ignored, and unsupported
or malformed diagrams stay visible as source. To see an example, open the `tui-plan` chat in the fake engine.

Markdown tables in assistant replies render as aligned terminal grids. Wide cells shrink with an ellipsis to fit
the pane, alignment markers are respected, inline math inside cells renders as math, and copying a grid copies the
original Markdown table.

## Agent orchestration

Hyperlattice can coordinate structured headless workers as a named orchestration run. Workers continue outside the commanding process, write newline-delimited execution events to a per-run journal, and can be inspected or continued from later CLI invocations.

```sh
hyperlattice orchestrate init --name refactor --goal "split the storage migration"
hyperlattice orchestrate spawn schema --prompt "update the schema" --worktree --owns 'crates/core/**'
hyperlattice orchestrate spawn api --prompt "update the API" --worktree --owns 'crates/engine/**'
hyperlattice orchestrate ls
hyperlattice orchestrate send schema "continue with the compatibility layer"
hyperlattice orchestrate read schema --tail 100
hyperlattice orchestrate wait schema api --timeout 30m
hyperlattice orchestrate events --tail 20
```

`orchestrate status` and `ls` refresh worker state incrementally from the bounded execution logs rather than rescanning prior output. `read --json` prints raw execution events, while the default output renders the worker's assistant text. `read --diff` prints the worker worktree's current `git diff`, `attach` opens the worker's native provider CLI session (or the Hyperlattice interface for Hyperlattice workers), and `cancel` terminates a non-terminal worker. Use `--run` with a run id, unique id prefix, or run name when the current run is not the intended target. `--json` is available on the creation, listing, status, wait, cancel, read, and event surfaces. Structured workers receive `HYPERLATTICE_RUN_ID` and `HYPERLATTICE_WORKER_ID` in their environment.

## Distributed engine daemon

Hyperlattice can run its live engine as a persistent daemon and serve multiple interactive clients over TCP or SSH. The daemon keeps a stable node identity and token in the data directory, persists a bounded engine-event journal with monotonic sequence numbers, compresses large frames, retransmits unacknowledged commands exactly once across reconnects, and replays only the events a client missed. If journal eviction removes part of the control-plane state base, the daemon synthesizes a fresh snapshot and active session statuses into the missing sequence positions before sending the retained journal.

```sh
hyperlattice daemon start --host 127.0.0.1 --port 7412 --node-name earth --tag heavy
hyperlattice daemon status
hyperlattice daemon connect-info
hyperlattice daemon connect
hyperlattice daemon connect --node builder
hyperlattice daemon connect --node ssh://builder.example.com
hyperlattice daemon discover --add
hyperlattice daemon peer add builder
hyperlattice daemon peer ls
hyperlattice daemon peer sessions builder
hyperlattice daemon place --provider codex
hyperlattice daemon connect --node auto --provider codex
hyperlattice daemon connect --node builder --session "distributed shell"
hyperlattice exec --node auto --provider codex "run the distributed tests"
hyperlattice daemon stop
```

`connect-info --json` prints the endpoint, token, node id, node name, daemon pid, and Hyperlattice version. Token authentication is required for every client. `daemon connect` starts the local daemon if needed, reads its token automatically, and opens the interactive interface against it. `daemon connect --node HOST` uses a registered SSH host or a bare SSH alias, starts the remote daemon when needed, discovers its owner-only token, and connects through `ssh -W` without copying credentials. Explicit remote clients use `hyperlattice --engine-server tcp://host:port` or `hyperlattice --engine-server ssh://host`, with `--engine-token <token>` or `HYPERLATTICE_ENGINE_TOKEN` when token discovery is not available. Daemon state files are written with owner-only permissions. The default listener is localhost-only; choose an explicit non-loopback `--host` only on a trusted private network or behind a secure tunnel.

The interactive interface shows the node name in the header while connected and marks it as reconnecting after a network interruption.

`daemon discover` passively probes literal host aliases in `~/.ssh/config` and online Tailscale peers for already-running Hyperlattice daemons over batch-mode SSH; `daemon discover --add` registers the reachable ones as peers without printing or copying tokens to the terminal. `daemon peer add NAME` registers another SSH daemon directly (or `daemon peer add NAME tcp://host:port --token TOKEN` for a TCP peer), starts SSH peers when needed, stores the token in an owner-only file, and hot-reloads peer changes without restarting the daemon.

The header summarizes how many peer nodes are online or offline and how many chats they report; clicking the nodes badge opens a Nodes page with peer load, memory headroom, remote session titles, projects, and statuses; pressing Enter on a peer or session opens it in a terminal pane through `daemon connect`. `daemon peer ls` includes presence, sessions, active turns, CPU load, capabilities, and the last connection error. `daemon peer sessions` lists recent non-archived session titles, projects, statuses, and update times reported by online peers. Nodes advertise OS, architecture, projects, providers, concurrency, and optional operator-supplied `--tag` labels. `daemon place` chooses the online node with the best provider quota headroom and lowest load matching `--tag`, `--os`, `--arch`, `--repository`, and `--provider` constraints; `daemon connect --node auto` attaches to that node directly; `--session <id-or-title>` opens a specific remote chat after connecting. `exec --node auto` uses the same placement for a headless prompt, so new work starts on the selected node. Remote execution maps the working directory to a unique remote project with the requested `--repository` name (or the local directory name when no repository constraint is given), avoiding accidental execution in a nonexistent local path on the worker.

`/handoff <node>` hands off an idle chat to a federated node; `/handoff auto` chooses a compatible node with capacity for the chat's provider and project. Headless users can request the same transfer with `hyperlattice daemon handoff <session-or-title|@last> <node>`, or wait for a success/failure result with `--wait`. Typing `/handoff` without a node opens an online-node picker. The source daemon transfers the transcript and, when the provider has exposed one, a native checkpoint reference. The first prompt after handoff also carries a bounded compact transcript context, so the target provider can continue the work even when that provider stores native session files only on the source machine; otherwise the result is explicitly marked as a transcript-only copy. Handoff maps the working directory into a same-named project on the target, prefers the same provider account label, queues the transfer until an active turn finishes, and archives the source chat after the target accepts it.

This is an incremental distributed-systems slice: engine commands and events use the daemon transport, while terminal panes use the existing multiplexor transport (including `/spawn --node` remote mux panes). The daemon listener recognizes initial mux handshakes and proxies them to the local mux endpoint recorded by the mux server (falling back to `127.0.0.1:7411`, or `--mux-proxy <host:port>`), so both engine and mux clients can share the daemon port after the daemon is running; the auto-discovered local mux path accepts either the daemon token or the mux token. Native in-place multi-client attachment to federated sessions (rather than a nested terminal pane), automatic background Tailscale registration, and migrating already-running OS processes remain follow-up work.

## Terminal multiplexor

Hyperlattice includes a persistent terminal multiplexor server. It keeps terminal programs running after the client exits, and normal CLI commands can create sessions, windows and panes, send input, resize terminals, inspect output, and attach or detach interactively.

```sh
hyperlattice mux new build
hyperlattice mux run -s build --split=right -- make
hyperlattice mux run -s build --split=below --shell=none -- /opt/tool/bin/x
hyperlattice mux send -s build --block <pane> --enter "printf hello"
hyperlattice mux capture -s build --block <pane>
hyperlattice mux cwd -s build
hyperlattice mux attach build
```

Sessions are independent groups of windows. Windows contain one or more terminal panes arranged with horizontal or vertical splits. `mux split` splits an existing pane, while `mux run` starts in a new window unless `--split` is given. Commands run through the login shell environment by default; use `--interactive` for interactive shell startup files, `--shell <shell>` to choose a shell, or `--shell=none` to exec the command directly. `--wait` returns the terminal child's exit status. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. Pane spawn commands accept `--scrollback ROWS` to give output-heavy or long-running panes their own memory limit. `mux capture --format html` preserves terminal styling, while `--format vt` preserves terminal control sequences. `mux capture --json` includes an opaque pane `revision`; passing `--since-revision <revision>` with the same format options returns an empty unchanged payload without rerendering or resending unchanged scrollback. `--lines <n>` captures only the last n terminal rows without rendering the retained prefix. Add `--json` where shown by `--help` for machine-readable output. `mux ls`, `mux inspect`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux rename`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux rename <target> <label>` labels a session, window, or pane after creation; pass `--kind` to disambiguate equal labels and `--clear` to remove one. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux cwd`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux pane move`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux pane move <pane> --to-session <session> [--to-window <window>]` moves a live pane without restarting its program; use `--new-window` to break it into its own window. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window move`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux window move <window> <position>` reorders windows using one-based positions. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux pane lock`/`unlock` protects monitored panes from accidental input; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux wait-event <kind>` blocks for lifecycle, title, bell, or shell events with optional session/pane/window filtering and timeout; `mux events --all` includes client connect/disconnect diagnostics.

Mux events carry a monotonic `seq`. `hyperlattice mux events --since-seq <seq>` first replays only journal entries after that cursor (`--since-seq latest` starts at the live tail), emits `sync_reset` when the requested cursor has fallen outside the bounded journal, and then continues live events without duplicates. `events` and `wait-event` also accept `--cursor-file <path>` to persist a best-effort cursor across consumer restarts; replay is at-least-once, so consumers should use `seq` for idempotency. The journal is bounded in memory, persisted as `events.jsonl` in the mux data directory, and reported by `hyperlattice mux server status`; `server run` and `server start` accept `--event-journal-events` plus `--event-journal-bytes` (plain bytes or KiB/MiB/GiB/KB/MB/GB) to tune that retention for busy or memory-constrained hosts; `wait-event --since-seq` uses the same reconnect cursor. `mux events` and `wait-event` automatically reconnect after transport loss or local backpressure, resubscribe from the latest received sequence, and avoid duplicating replayed events. `mux attach` keeps the terminal open with an in-place reconnecting status line after transport loss, tracks elapsed time and retry attempts, buffers up to 64 KiB of typeahead while disconnected (`Ctrl-B u` discards it), replays it after reconnect, and restores the current snapshot and resized terminal dimensions instead of abandoning the session. Event JSON includes `seq`, while the human-readable stream prints the sequence and replay status inline.

The attach view infers the sole session when the target is omitted and uses a `Ctrl-B` prefix: `Ctrl-B d` detaches, `Ctrl-B c` creates a window, `Ctrl-B n`/`Ctrl-B p` or Right/Left switch pane focus, digits select windows, `Ctrl-B z` zooms the focused pane, and `Ctrl-B x` closes it. `Ctrl-\` also detaches. Terminal resizing is sent to the server and the pane layout is resized to fit. When multiple clients attach to one session, the most recently attached client controls the layout size by default and the previous client's size is restored when it detaches; `mux server run --resize-policy active-client|smallest|fixed` chooses between that, the smallest attached viewport, or the first attached viewport fixed for later clients. The server starts automatically when needed; `hyperlattice mux server status`, `run`, and `stop` manage it explicitly, and `mux ping` measures server round-trip latency. Use `--scrollback` on `server run` to choose the retained scrollback rows per pane. Session, window, and pane layout metadata is stored incrementally with owner-only permissions and restored when the server restarts; empty shell panes and commands spawned with `--resume` are restarted with their original working directory and labels.

Each mux server owns a stable node identity stored in its data root. `mux server run --node-name laptop --node-tag macos` overrides the advertised name and capability tags; `mux server status` reports the node, platform, memory usage, session count, and pane count. Named remote mux hosts use the same registry as distributed split panes, so `/spawn --node <host>` can target SSH hosts or direct TCP/Tailscale nodes with stored tokens, while `/spawn --node auto` places a pane on the least-loaded matching online node and repeated `--require tag:<tag>` constraints must all match.

Server-side automations react to mux events even when no client is attached. For example, `hyperlattice mux automation add build-finished --event pane_exited -- /bin/sh -c 'echo pane exited >> build.log'` runs on the server with `HL_MUX_EVENT_KIND`, `HL_MUX_EVENT_JSON`, `HL_MUX_SESSION`, `HL_MUX_WINDOW`, and `HL_MUX_PANE` in its environment. Use `--session` to restrict a rule, `--once` for a single match, `automation ls --json` for run counts and errors, and `automation remove` to delete rules. Rules are stored in the mux data directory with owner-only permissions and reload when the mux server restarts. Sessions are independent groups of windows. Windows contain one or more terminal panes arranged with horizontal or vertical splits. `mux split` splits an existing pane, while `mux run` starts in a new window unless `--split` is given. Commands run through the login shell environment by default; use `--interactive` for interactive shell startup files, `--shell <shell>` to choose a shell, or `--shell=none` to exec the command directly. `--wait` returns the terminal child's exit status. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux capture --format html` preserves terminal styling, while `--format vt` preserves terminal control sequences. Add `--json` where shown by `--help` for machine-readable output. `mux broadcast` sends the same input to every running pane in one session, or across all sessions with `--all`, making coordinated cross-session operations possible without attaching to each pane. `mux ls`, `mux window ls`, `mux pane ls`, `mux swap`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux layout even-columns`/`even-rows`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window layout`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux window layout columns|rows|main-left|main-top|tiled [window]` rearranges live panes without restarting them. `mux send --enter` appends Enter in the same atomic pane write as the preceding text or standard input. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics; repeat `--kind <event>` or use a trailing `*` to filter the stream server-side. Use `--pane` and `--window` to restrict events to a pane or window. `mux pane ls --json --since-revision <revision>` returns a revisioned pane list and omits the pane payload when nothing changed; use revision `0` for the initial list. `mux window ls --json --since-revision <revision>` uses the same revisioned polling protocol for windows.
Server-side automations react to mux events even when no client is attached. For example, `hyperlattice mux automation add build-finished --event pane_exited -- /bin/sh -c 'echo pane exited >> build.log'` runs on the server with `HL_MUX_EVENT_KIND`, `HL_MUX_EVENT_JSON`, `HL_MUX_SESSION`, `HL_MUX_WINDOW`, and `HL_MUX_PANE` in its environment. Use `--session` to restrict a rule, `--once` for a single match, `automation ls --json` for run counts and errors, and `automation remove` to delete rules. Rules are stored in the mux data directory with owner-only permissions and reload when the mux server restarts. Sessions are independent groups of windows. Windows contain one or more terminal panes arranged with horizontal or vertical splits. `mux split` splits an existing pane, while `mux run` starts in a new window unless `--split` is given. Commands run through the login shell environment by default; use `--interactive` for interactive shell startup files, `--shell <shell>` to choose a shell, or `--shell=none` to exec the command directly. `--wait` returns the terminal child's exit status. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux capture --format html` preserves terminal styling, while `--format vt` preserves terminal control sequences. Add `--json` where shown by `--help` for machine-readable output. `mux broadcast` sends the same input to every running pane in one session, or across all sessions with `--all`, making coordinated cross-session operations possible without attaching to each pane. `mux ls`, `mux window ls`, `mux pane ls`, `mux swap`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux layout even-columns`/`even-rows`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window layout`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux window layout columns|rows|main-left|main-top|tiled [window]` rearranges live panes without restarting them. `mux send --enter` appends Enter in the same atomic pane write as the preceding text or standard input. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics; repeat `--kind <event>` or use a trailing `*` to filter the stream server-side. `mux pane ls --json --since-revision <revision>` returns a revisioned pane list and omits the pane payload when nothing changed; use revision `0` for the initial list. `mux window ls --json --since-revision <revision>` uses the same revisioned polling protocol for windows. `mux ls --json --since-revision <revision>` uses it for sessions as well. `mux inspect <session> --json --since-revision <revision>` revision-polls the full session tree. `mux paste --json --since-revision <revision>` revision-polls the shared clipboard without resending unchanged payload bytes. `mux automation ls --json --since-revision <revision>` revision-polls server automation definitions and run state. `mux pane inspect <pane> --json --since-revision <revision>` revision-polls one pane.

Mux servers can run on a cloud VM, build box, or home server. Start one with an explicit interface and port, print its connection details, then use those details from another machine: The attach view uses a `Ctrl-B` prefix: `Ctrl-B d` detaches, `Ctrl-B c` creates a window, `Ctrl-B n`/`Ctrl-B p` or Right/Left switch pane focus, digits select windows, `Ctrl-B z` zooms the focused pane, and `Ctrl-B x` closes it. `Ctrl-\` also detaches. Terminal resizing is sent to the server and the pane layout is resized to fit. The server starts automatically when needed; `hyperlattice mux server status`, `run`, and `stop` manage it explicitly; status includes the server process memory usage when the platform exposes it. Use `--scrollback` on `server run` to choose the retained scrollback rows per pane. The attach view uses a `Ctrl-B` prefix: `Ctrl-B d` detaches, `Ctrl-B c` creates a window, `Ctrl-B n`/`Ctrl-B p` or Right/Left switch pane focus, digits select windows, `Ctrl-B z` zooms the focused pane to the full terminal size, and `Ctrl-B x` closes it. The server starts automatically when needed; `hyperlattice mux server status`, `run`, and `stop` manage it explicitly. The attach view uses a `Ctrl-B` prefix: `Ctrl-B d` detaches, `Ctrl-B c` creates a window, `Ctrl-B n`/`Ctrl-B p` cycle pane focus, arrow keys move focus directionally (`mux focus direction:left` and friends), `Ctrl-B ;` toggles the last pane, digits select windows, `Ctrl-B z` zooms the focused pane, and `Ctrl-B x` closes it. The attach view uses a `Ctrl-B` prefix: `Ctrl-B d` detaches, `Ctrl-B c` creates a window, `Ctrl-B n`/`Ctrl-B p` or Right/Left switch pane focus, digits select windows, `Ctrl-B z` zooms the focused pane, and `Ctrl-B x` closes it. The emulator answers device-status, cursor-position, and OSC 4 indexed-color queries with a deterministic ANSI/256-color palette so color-aware applications do not block while probing the terminal.

```sh
hyperlattice mux server run --host 0.0.0.0 --port 7411
hyperlattice mux server connect-info --json
hyperlattice mux --server tcp://host.example:7411 --token <token> attach build
``` The server also has one clipboard shared by every multiplexor session. `hyperlattice mux copy "text"` stores text (or standard input when no argument is given), `hyperlattice mux paste` writes it to standard output, and `hyperlattice mux paste --send --session <session>` types it into the focused pane. Programs running in panes can use OSC 52 clipboard sequences as well: copies update the same shared clipboard, and paste queries receive it in the requesting pane. The clipboard is intentionally selection-independent, so a copy made by one session or selection can be pasted anywhere else; payloads are capped at 8 MiB. `mux copy --clear` clears it.

Named SSH or TCP/Tailscale hosts can be stored once and reused by mux commands:

```sh
# --engine-endpoint is optional and only needed for a non-default engine port:
hyperlattice hosts add builder ssh://builder@example.com/127.0.0.1:7411 --engine-endpoint ssh://builder@example.com/127.0.0.1:7412
hyperlattice hosts add tailnet-builder tcp://100.64.0.2:7411 --token <token>
hyperlattice hosts add tailscale-builder tcp://100.64.0.3:7411 --tailscale
hyperlattice hosts discover --online
hyperlattice hosts ls --json
hyperlattice hosts status builder
hyperlattice hosts sessions
hyperlattice hosts attach builder build  # session may be omitted when the node has exactly one
hyperlattice mux --host builder ls
hyperlattice hosts remove builder
```

`hyperlattice hosts ls` prints endpoints and the configured authentication mode without exposing mux tokens. `hyperlattice hosts sessions` concurrently lists mux sessions across the local node and registered hosts, deduplicating registrations that resolve to the same stable `NodeId` and preserving the last successful owner-only session cache when a node later goes offline; use `--json` for federated automation, `--cached` for instant read-only browsing, then attach directly with `hyperlattice hosts attach HOST [SESSION]`; the session may be omitted when the node has exactly one. Remote shell panes keep a bounded compressed output journal on the mux server, so reconnects and congested streams replay only missing bytes when possible instead of recapturing the terminal; they use zero server-side scrollback because the local pane remains the scrollback store. Local mux clients prefer an owner-only Unix control socket when one is available, while TCP remains available for remote and SSH-forwarded access.

`hyperlattice hosts discover` reads `tailscale status --json` and prints Tailscale peer names, platforms, mesh IP addresses, and suggested `tcp://<ip>:7411` endpoints; use `--online` to omit offline peers. Discovery is read-only by default, while `hyperlattice hosts discover --add` explicitly registers discovered peers as tokenless Tailscale-authenticated hosts without overwriting existing names; token-based TCP registration remains a separate explicit `hosts add` decision.

A daemon started with `hyperlattice daemon mux start --tailscale` binds its Tailscale IPv4 address on port 7411 and enables `tailscale whois` authentication automatically; the lower-level equivalent is `--host 0.0.0.0 --port 7411 --tailscale-auth` (or the same `mux server run` flags). This authenticates direct Tailscale peers without a copied mux token. Successful whois identities are cached for one minute (and failures for five seconds, bounded to 256 peers) so reconnecting panes do not spawn a lookup every time; at most four uncached whois lookups run concurrently. This is opt-in because any reachable peer in the tailnet can control that mux; use Tailscale ACLs to restrict access. On the client, register the peer with `hosts add NAME tcp://100.x.y.z:7411 --tailscale`; token-based TCP registration remains unchanged.

SSH transport authenticates with the local OpenSSH client. TCP host tokens are stored in the owner-only hosts registry and can also come from `HYPERLATTICE_MUX_TOKEN`; use TCP only on a private or mesh network because the mux transport itself is not encrypted. When no `--token` is provided, Hyperlattice securely reads the remote server's connection token through the same SSH account, starts the remote server on the configured loopback address when it is missing, and reuses short-lived OpenSSH control connections to avoid repeated handshake cost.

`hyperlattice nodes` probes the local daemon and every named SSH/TCP host concurrently, printing one table of online state, node identity, platform, capability tags, sessions, panes, memory, round-trip latency, and endpoint. Use `--json` for automation, `--jobs` to bound concurrency, `--timeout` for slow networks, `--no-autostart` for read-only checks, `--watch` for a live federated node table, and `--strict` when scripts should fail if any node is offline. Each live probe updates an owner-only cache; `hyperlattice nodes --cached` prints the last known node topology immediately without contacting the network, which keeps offline machines visible in scripts and dashboards. When registered hosts exist and the placement cache is stale, the TUI refreshes it in the background at startup and every 30 seconds so `/spawn --node auto` usually has fresh load data without blocking input. Federated session topology is refreshed on the same schedule, keeping `hosts sessions --cached` useful as a near-instant offline/impaired-network view.

On macOS, `hyperlattice daemon mux start` installs and starts a user launchd agent that keeps the local mux daemon running across client restarts. `daemon mux status`, `stop`, `restart`, and `uninstall` manage it; starting again with changed daemon options atomically replaces the launchd definition, while `daemon mux run` keeps the same daemon in the foreground for debugging. `daemon mux doctor` checks server reachability, stable node identity, owner-only state-file permissions, network exposure, memory reporting, and launchd health; `--fix` repairs unsafe state-file permissions and removes server state for a dead pid when possible. `daemon mux logs` prints bounded recent launchd output without loading the whole log, while startup and `daemon mux rotate-logs` keep one previous generation after a log exceeds 1 MiB. The daemon accepts the same `--node-name`, `--node-tag`, and `--resize-policy` options as `mux server run`.

`HYPERLATTICE_MUX_ENDPOINT` and `HYPERLATTICE_MUX_TOKEN` can replace the two flags for scripts. The token authenticates clients, but the mux transport is not encrypted; use a private network or SSH transport when crossing an untrusted network. `ssh://[user@]host[:ssh-port][/remote-address:remote-port]` connects through the OpenSSH client using key or agent authentication; omit the path for the conventional `127.0.0.1:7411` remote address, for example `--server ssh://builder@example.com/127.0.0.1:7411`. Reused SSH connections automatically create a loopback-only local forward and cache the discovered mux token in an owner-only file so later commands avoid another SSH process.

## Controls

| Input | Action |
| --- | --- |
| `Enter` | Send the prompt, or steer the running turn |
| `Tab` | Queue the prompt during a turn |
| `Ctrl+Enter` or `/send-next` | Send the prompt and open the next chat. While the slash menu is open, send the typed text without accepting the completion. When the prompt is empty during a turn, send the oldest queued prompt |
| `Ctrl+S` or `/stash` | Stash the draft and attachments; press again in an empty prompt to restore one |
| `Alt+Enter`, `Shift+Enter`, or `Ctrl+J` | Insert a line break |
| `Up` and `Down` | Move between lines or recall prompts at the ends of the draft |
| `Ctrl+A` and `Ctrl+E` | Move to the start or end of the current line |
| `Ctrl+K`, `Ctrl+U`, and `Ctrl+W` | Delete to the end of the line, start of the line, or previous word |
| `Esc` | Close a menu, decline a permission request, or interrupt a turn |
| `Ctrl+C` | Close a menu, interrupt a turn, or clear an idle draft |
| `Ctrl+D` or `Ctrl+Q` | Exit from an empty, idle prompt with `Ctrl+D`. Exit from any pane with `Ctrl+Q`. |
| `/` | List commands such as `/new`, `/resume`, `/model`, and `/permissions` |
| Large paste | Text of 32 KiB or more is saved as a text-file attachment instead of filling the editor. Use `/paste-inline` to force clipboard text into the editor |
| `@` | Mention a project file, or insert another project folder path into the prompt |
| `/note [text]` | Attach a searchable note to the current session; submit an empty note to clear it |
| `/pin-project` | Pin the active chat's project at the top of the chats list; run it again to unpin |
| `/archive-project` | Hide the active chat's project from the chats list; restore it with `/archived-projects` |
| `Alt+P` and `Shift+Tab` | Open the model or permission picker |
| `Ctrl+P` or `Ctrl+Shift+P` | Search commands, projects, sessions, and settings. Use `Ctrl+Shift+P` when the shell has focus. |
| `Ctrl+B` or `«` | Hide the session sidebar. `Ctrl+B` or `≡` shows it again |
| `Ctrl+Alt+N` or `/scratch` | Start a scratch chat in a dedicated folder grouped under the scratch project |
| `/spawn [--node host] [command]` | Add a shell or agent pane. The command can be any agent CLI, for example `/spawn codex --model codex-small`; `--node` runs it through a registered remote mux host or same-named daemon peer |
| `/remote-attach <host> [session[/pane]]` | Attach a split pane to the active pane of an existing remote mux session without taking ownership of it; omitting the session uses the host's only session, and an optional pane id selects a non-focused pane |
| `Ctrl+Shift+G` or `/grid <count>` | Split the right side into a grid of chats sized to the available space. `/orchestrate [pane]` marks a pane as the controller |
| `Ctrl+Alt+D` | Split with a shell |
| `/terminal` | Open a regular shell terminal tab |
| `/cd <path>` | Change the chat's working folder |
| `/move` | Move the chat to another project workspace |
| `/research <topic>` | Ask for a research brief using LaTeX and diagrams where useful |
| `/search-all <text>` | Search all chats; unquoted words can be apart, and double quotes require words together |
| `/attach <path>` | Attach a file or folder to the next prompt |
| `/recall <text>` | Search other chats, choose a match, and insert bounded relevant context into the current prompt |
| `Alt+G` or `/diff` | Review Git changes in the active session's workspace |
| `F6` and `Shift+F6` | Move focus between the chats list, the main chat and each split pane |
| `F2` in the chats list | Rename the focused chat |
| `Esc` in the chats list or history | Go back to the prompt |
| `?` on an empty prompt | Show every shortcut |
| Mouse | Click a pane to focus it, click a chat to open it, click the usage meter, or scroll. Drag across the conversation to select text and copy it. A selected equation or diagram copies as its LaTeX or Mermaid source |

The pill at the bottom left names the focused pane, and the hints next to it list that pane's keys. The focused pane also has a highlighted edge. Background completions and permission requests ring the terminal bell and emit terminal-native desktop notification sequences in terminals that support them.

Use `--config-dir` and `--data-dir` to keep a demo run separate from your usual settings. For a repeatable setup across machines, pass `--home` with one absolute folder that holds both config and data, or set `HYPERLATTICE_HOME`; `HYPERLATTICE_CONFIG_DIR` and `HYPERLATTICE_DATA_DIR` can override the two folders individually. Command-line flags take precedence over environment variables. To set your own keyboard shortcuts, edit `keybindings.toml` in the config directory.

Move settings to another machine without copying credentials:

```sh
hyperlattice export-settings settings.json
# copy settings.json to the other machine
hyperlattice import-settings settings.json
```

The export contains keybindings, preferences, themes and cached agent options; it never includes account profiles or credentials. Existing files are not replaced unless you pass `--force`.

## Shared clipboard history

Text copied anywhere in Hyperlattice is also kept in a bounded local history shared by every Hyperlattice window, chat pane, terminal pane and CLI invocation on the machine. The history retains at most 200 entries and 16 MiB of text; individual entries over 1 MiB are not retained. Type `/clipboard` to search that history and paste an older entry into the focused composer or terminal.

The same store is scriptable without opening the interface:

```sh
hyperlattice clipboard copy "text to keep"
hyperlattice clipboard copy "large local text" --no-system
printf 'build output' | hyperlattice clipboard copy
hyperlattice clipboard list
hyperlattice clipboard list --json --limit 20 --search "build output"
hyperlattice clipboard paste --search "build output"
hyperlattice clipboard paste --index 2
hyperlattice clipboard watch --interval-ms 500
hyperlattice clipboard remove --search "temporary token"
hyperlattice clipboard clear --keep 20
```

`clipboard copy` also mirrors text to the operating-system clipboard when one is available. `clipboard watch` runs in a supervised terminal, automation, or mux window and records system clipboard text as it changes; use `--once` for a single manual import. Repeat `--exclude <text>` or pass `--exclude-file <path>` with newline-delimited text to avoid recording sensitive clipboard contents. Because watching records copied text, run it only where clipboard contents may be retained in history. `clipboard paste` prints the exact stored text, so it works in pipes and on machines without a desktop clipboard; add `--system` to mirror it back to the operating-system clipboard. `clipboard send <ssh-destination>` copies a history entry into another machine's shared clipboard history over SSH, and `clipboard receive <ssh-destination>` imports that machine's newest entry locally; both use BatchMode SSH and never place clipboard text in command-line arguments. Entries are numbered newest first. `clipboard clear --older-than 7d` removes aged entries and accepts `s`, `m`, `h`, or `d` units. `clipboard remove --index` or `--search` deletes one sensitive or stale entry without clearing the rest. `clipboard export <file>` writes the history as portable newline-delimited JSON, and `clipboard import <file>` merges it on another machine while skipping duplicate entry ids; `--dry-run` previews the merge.

## Session deletion

Delete a session from Hyperlattice without opening the interface. Native agent CLI history remains intact.

```sh
hyperlattice delete <session-id>
hyperlattice delete @last
```

## Connect usage accounts

Hyperlattice has six built-in slots: Codex Main, Codex Alt, Devin Main, Devin Alt, Claude Main and Cursor Main. The sidebar lists only the slots that are signed in. If the sidebar is hidden, press `Ctrl+B`. The Main slots use your existing CLI logins. If `~/.codex-alt` holds a Codex login, Codex Alt uses it automatically. An explicit `--data-dir`, `--home`, `HYPERLATTICE_DATA_DIR` or `HYPERLATTICE_HOME` starts with separate profiles.

Type `/accounts`, press `Ctrl+U`, or click the usage meter to open **Accounts & usage**. To connect a signed-out slot, choose **+ Add account**. Signed-out slots are listed at the top as "Sign in to …". Choose one of these ways to connect:

| Method | Accounts | What happens |
| --- | --- | --- |
| Sign in with the official CLI | Codex, Devin | Hyperlattice hands the terminal to `codex login --device-auth` or `devin auth login`. A device code works in any browser, so the Alt login cannot land on your Main browser session |
| Sign in with the browser | Codex, Devin | Opens the sign-in page and copies the link. If the browser picks the wrong account, paste the link into a private window |
| Use an existing profile folder | Codex | Points the slot at a Codex home that already has a login, such as `~/.codex-alt` |
| Paste an API key or token | Devin | Saves a Devin key or session token in this slot's profile, the same key that `WINDSURF_API_KEY` takes |

For Devin Alt, the CLI method moves your Devin Main login aside while `devin auth login` runs. When it finishes, Hyperlattice moves the new login into the Alt profile and restores Main. If Hyperlattice stops in the middle, it restores Main the next time it starts.

You can also run `hyperlattice login codex-alt` or `hyperlattice login devin-alt` from your shell. That command prints the sign-in link. Run `hyperlattice accounts` to list connected account slugs, providers, identities, and profile types without opening the UI; add `--json` for newline-delimited JSON or `--account <slug-or-provider>` to filter. Run `hyperlattice usage` to print every account's quota windows; add `--json`, `--account <name>`, or `--spend` to include tokens used in the last 5 hours and 7 days. Run `hyperlattice usage` to print every account's quota windows without opening the UI; add `--json` for newline-delimited JSON, `--account <name>` to filter by account or provider, or `--spend` to include tokens used in the last 5 hours and 7 days. Run `hyperlattice mcp` to print configured MCP servers, transport, verification state, and exposed tools without opening the UI; it accepts the same `--json` and `--account` filters.

List imported projects and their session counts with `hyperlattice projects`; add `--json` for newline-delimited JSON with project id, name, root, total, active, and archived session counts. Use `hyperlattice stats` for a compact cross-account activity summary with recent-session counts, provider totals, and project totals; add `--json` or filter with `--account` and `--project`.

List the model and reasoning-effort choices each account exposes with `hyperlattice models`. Plain output is tab-separated account/provider/model/label/model-efforts; use `--json` for newline-delimited JSON and `--account <slug-or-provider>` to filter it. Each JSON model carries the effort choices known for that model. The separate account-level `efforts` array is the cached list most recently reported for the account's selected model; it can be empty until the agent reports capabilities and is not valid for every model.

**Accounts & usage** shows each signed-in account with its plan, its usage windows, reset times and the tokens it used in the last 5 hours and 7 days. Press `Enter` to sign in again, `X` to sign out, `D` to remove an added account and `R` to refresh. The sidebar shows each account's highest usage percentage and when that limit resets. A tilde marks a stale reading. A reset time appears only when the window has usage and the provider reports when it resets. Usage refreshes every five minutes.

Codex usage needs the Codex CLI. Devin usage needs the Devin CLI and `curl`. It uses the same account status service as the Devin CLI. Claude shows token counts from its session logs but no limit windows.

## Command bar

The bottom row inside the prompt box shows the model, reasoning effort and speed, and reminds you that `Alt+Enter` adds a line. Nothing is drawn under the prompt box. Click an item to change it. Type `/statusline` to choose which items appear and in what order. You can add the account, mode, approvals, the model with its reasoning level, tokens used, context used, the 5-hour and weekly limits, the Git branch, the working folder and the goal. `Space` shows or hides an item, `Left` and `Right` move it, and `Enter` saves.

## Split screen

`/spawn` opens a shell pane on the right half of the window; `/spawn <command>` starts any CLI or coding agent there, such as `/spawn codex --model codex-small` or `/spawn claude --model sonnet`. `/spawn --node <host> [command]` opens the pane through a registered remote mux host or same-named daemon peer, shows the host name and connection state in the pane header, and reconnects to the persistent remote shell after network interruptions. `/remote-attach <host> [session[/pane]]` attaches the split pane to the active or explicitly selected pane of an existing remote mux session for zero-migration shared control; closing that local view detaches instead of killing the remote pane. Running `/remote-attach` without arguments opens a searchable picker built from the warm federated session cache. Omitting the session attaches the host's only session, while multi-session hosts report the available short session ids. `/spawn --node auto` picks the least-loaded online registered host and fails with guidance when none qualify; repeated `--require tag:<tag>`, `--require repo:<repo>`, `--require os:<os>`, and `--require arch:<arch>` constraints must all match. The top right corner of the header shows the `/spawn` hint, and clicking it does the same. `/terminal` remains a shorthand for a plain shell. Type in an empty Hyperlattice chat pane to start a new chat there, or pick a chat in the sidebar to open it in the pane you focused last. Drag the line between the main chat and the panes to resize them. Narrow windows place the split below the chat instead.

Split the focused pane to the right with `Ctrl+D` or below with `Ctrl+Shift+D`. `Ctrl+Shift+G` asks how many chats you want and arranges them in a grid. `/spawn` is not limited to the number of panes that fit comfortably; dense grids shrink to the available space. `Ctrl+Alt+D` or the **+ Shell** button opens a shell instead. Drag a divider between panes to resize them. Use `Ctrl+Alt+Arrow` to move between neighboring panes. `Ctrl+Shift+Z` zooms the focused pane or restores the layout. `Ctrl+W` closes the focused shell. `Alt+Shift+F` searches shell scrollback, `Ctrl+Shift+C` copies the visible shell text, and `Ctrl+Shift+K` clears the focused shell buffer. `Ctrl+Shift+B` hides the main chat so the panes fill the window.

`/orchestrate` marks the focused pane as the orchestrator, `/orchestrate <number>` chooses a pane, and `/orchestrate off` clears the role. When the orchestrator is a shell, its keystrokes and pasted input fan out to the other shell panes. `/broadcast <command>` sends one command to every worker shell in every terminal tab while skipping the orchestrator. When the orchestrator is a Hyperlattice chat, prompts submitted to it are also sent to the other chat panes in that split. Focus any chat pane and use `/model <name>` to change only that pane's model; shell panes can launch a different model directly through `/spawn <agent-command>`.

## Review Git changes

Start Hyperlattice in a Git working tree and run `/diff`. Choose a file with the arrow keys and press `Enter` to read its patch. The viewer shows staged, unstaged, and untracked changes. Press `r` to refresh or `Esc` to go back.
