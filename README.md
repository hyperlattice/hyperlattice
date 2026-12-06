# Hyperlattice

Hyperlattice is a terminal hub for coding agents. It lists your real Codex, Claude Code and Devin chats in one sidebar, shows each chat's history, and tracks usage for every signed-in account, including Alt accounts.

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

On a new machine, Hyperlattice starts the setup wizard when no signed-in agent account is found. It shows where Hyperlattice keeps its per-user config and data, checks the Codex, Claude Code and Devin CLIs, prints the right install command for your operating system, and can start the official sign-in flow for your first account.

```sh
hyperlattice setup
```

When no agent CLI is present, the wizard can install them interactively. Use `hyperlattice setup --install` to run the official installers without that prompt.

Use `hyperlattice setup --json` for machine-readable diagnostics in bootstrap scripts. `bootstrap --script <file>` streams a project setup script into the remote shell after installation.

Use `hyperlattice setup --check` for the same diagnostics without prompts, and add `--strict` when automation should fail unless an agent CLI and signed-in account are ready.

Optional shell completions are available with `hyperlattice completion bash` (or `zsh`, `fish`, `powershell`, `elvish`); save the output in your shell's completion directory. Bash, fish and zsh users can install them automatically with `hyperlattice completion bash --install`, `hyperlattice completion fish --install` or `hyperlattice completion zsh --install`.

Pick an earlier chat in the sidebar to read it, or type a message and press `Enter` to continue it in its CLI. Press `?` on an empty prompt to see every shortcut. Use `/quit` to leave.

Hyperlattice imports the 200 most recent chats from each store:

| Agent | Store |
| --- | --- |
| Codex | `sessions/` in each account's Codex home, such as `~/.codex` and `~/.codex-alt` |
| Claude Code | `~/.claude/projects` |
| Devin | `sessions.db` in the Devin CLI data folder |

`hyperlattice --engine fake` runs the demo engine with sample chats instead.

List imported chats without opening the interface, newest first:

```sh
hyperlattice sessions
hyperlattice sessions --json
```

The plain output is tab-separated: session id, account slug, then title. `--json` prints one object per line with the id, title, account, provider, project id/name/root, folder, branch, update time, and archive state. Add `--archived` to include archived chats. Use `--account <slug-or-provider>` to list only chats owned by one account or provider, and `--project <name-id-or-folder>` to list chats in one project. `--search <text>` case-insensitively searches transcript contents concurrently (`--jobs 1..32`, default 8) and includes a match count in JSON rows. Use `--since <rfc3339-or-age>` for incremental syncs (`30m`, `24h`, or `7d`) and `--limit <count>` to cap output.

Export a chat without opening the interface:

```sh
hyperlattice export <session-id> transcript.md
hyperlattice export <session-id> transcript.html
hyperlattice export <session-id> transcript.jsonl
hyperlattice export <session-id> -  # Markdown on standard output
```

The output extension selects Markdown, HTML, or JSON Lines, matching the interactive `/export` command. Use `@last` instead of a session id to export the most recently updated chat. Add `--format markdown`, `--format html`, or `--format jsonl` to override the extension, especially when writing to standard output.

Export every non-archived chat into a folder with `hyperlattice export-all <folder>`, or list session ids after the folder to export only those chats (including archived chats selected explicitly). It loads up to eight transcripts at a time by default (`--jobs` adjusts the limit), names files from the title and session id, and prints tab-separated `session id`/`path` rows; add `--json` for machine-readable rows, `--format html` or `--format jsonl` for another format, `--archived` to include archived chats, `--since`/`--limit` for incremental backups, and `--account` or `--project` to filter by the same case-insensitive account/provider and project/id/folder selectors as `hyperlattice sessions`.

Run one prompt without opening the interface, for scripts or CI-like automation:

```sh
hyperlattice exec --timeout 300 "summarize this repository"
cat prompt.md | hyperlattice exec -
```

The command prints only the assistant's text, uses the current folder as the project, and defaults to the agent's automatic workspace permission mode. Use `-` as the prompt to read it from standard input, or `--output-last-message answer.md` to save the final reply. Use `--account`, `--cwd`, `--model`, `--effort`, `--permission read-only`, or `--permission full-access` to override the run. Add `--worktree` to run in a new Git worktree, optionally with `--branch <name>`. Add `--json` to print only newline-delimited JSON on standard output: a `turn_started` line with session metadata, one `agent` line per agent event, and a final `result` line with `success`, `response`, `session`, `error` and token/cost `usage` when the agent reports it. Pass that session id back with `--session <uuid>` to continue the same chat instead of creating a new one, use `--last` to continue the most recent chat, or use `--fork <uuid>` to branch a copy of an existing chat. Repeat `--image <path>` or `--file <path>` to attach inputs to the prompt. The exit code is nonzero when the run fails.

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

## Terminal multiplexor

Hyperlattice includes a persistent terminal multiplexor server. It keeps terminal programs running after the client exits, and normal CLI commands can create sessions, windows and panes, send input, resize terminals, inspect output, and attach or detach interactively.

```sh
hyperlattice mux new build
hyperlattice mux run -s build --split=right -- make
hyperlattice mux run -s build --split=below --shell=none -- /opt/tool/bin/x
hyperlattice mux send -s build --block <pane> "printf hello\n"
hyperlattice mux capture -s build --block <pane>
hyperlattice mux attach build
```

Sessions are independent groups of windows. Windows contain one or more terminal panes arranged with horizontal or vertical splits. `mux split` splits an existing pane, while `mux run` starts in a new window unless `--split` is given. Commands run through the login shell environment by default; use `--interactive` for interactive shell startup files, `--shell <shell>` to choose a shell, or `--shell=none` to exec the command directly. `--wait` returns the terminal child's exit status. `mux ls`, `mux window ls`, `mux pane ls`, `mux focus`, `mux zoom`, `mux resize`, `mux window close`/`mux pane close`, `mux kill`, `mux wait`, and `mux events` cover scripted control; `mux events --all` includes client connect/disconnect diagnostics. `mux capture --format html` preserves terminal styling, while `--format vt` preserves terminal control sequences. Add `--json` where shown by `--help` for machine-readable output.

The attach view uses a `Ctrl-B` prefix: `Ctrl-B d` detaches, `Ctrl-B c` creates a window, `Ctrl-B n`/`Ctrl-B p` or Right/Left switch pane focus, digits select windows, `Ctrl-B z` zooms the focused pane, and `Ctrl-B x` closes it. `Ctrl-\` also detaches. Terminal resizing is sent to the server and the pane layout is resized to fit. The server starts automatically when needed; `hyperlattice mux server status`, `run`, and `stop` manage it explicitly. Use `--scrollback` on `server run` to choose the retained scrollback rows per pane.

## SSH cloud workspaces

`hyperlattice remote` (alias `cloud`) keeps named SSH workspace profiles in `remotes.toml` under the config directory. A profile stores the host, optional user/port/identity file/jump host/keepalive interval/connection reuse lifetime, and remote workspace folder. Sync uses `rsync` and excludes common build/dependency folders; repeatable `--exclude` options on `remote sync` or a syncing `remote run` add project-specific patterns, `--delete` makes the remote folder an exact mirror, `--bwlimit <kibps>` caps transfer rates on shared or metered connections, `--checksum` verifies content rather than only size and timestamp, `--partial` keeps interrupted transfers resumable, `--stats` prints transfer statistics, `--dry-run` uses rsync itemization to preview the same operation without writing workspace files, `--download` reverses the sync to bring the remote workspace back into the local folder, and the same option on `remote run` downloads results after the command finishes. Commands run in batch mode through SSH and return the remote exit status; `--timeout <seconds>` stops a hung remote command or agent run locally with exit status 124 (the remote process may rely on SSH hangup handling to terminate), repeatable `--env NAME=value` options set remote command environment variables with shell-safe quoting. Repeatable `--env-file <path>` options load newline-delimited `KEY=VALUE` entries so secrets stay out of shell history; explicit `--env` values are applied after file values. `shell` opens an interactive login shell in the workspace, and `doctor` checks the local tools, SSH connection, workspace permissions, and remote `rsync` installation and whether a Hyperlattice executable is available. `remote run-all <names> -- <command>` runs the same batch command across a comma-separated fleet and returns the first nonzero status; `--stop-on-error` stops scheduling after the first failure, and `--jobs <1-8>` runs workspaces concurrently.

```sh
hyperlattice remote vm init-spec fleet.toml
hyperlattice remote vm create builder --cpus 4 --memory 4G --disk 20G --bootstrap
hyperlattice remote vm create worker --count 3 --cpus 2 --memory 2G
hyperlattice remote vm status builder
hyperlattice remote vm wait builder --timeout 120
hyperlattice remote vm list
hyperlattice remote vm stop builder-1 builder-2
hyperlattice remote vm snapshot builder --snapshot clean-build
hyperlattice remote vm clone builder builder-copy
hyperlattice remote vm restore builder clean-build --destructive
hyperlattice remote add existing build.example.com --user ubuntu --path work/project
hyperlattice remote sync builder --delete --exclude ".large-cache/"
hyperlattice remote sync builder --dry-run
hyperlattice remote sync builder --download --local ./restored-workspace
hyperlattice remote run builder --sync --download --env CARGO_TERM_COLOR=always -- cargo test --workspace
hyperlattice remote run-all builder,backup -- cargo test
hyperlattice remote agent builder "fix the failing cloud tests" --sync --download
hyperlattice remote push builder ./result.tar.gz artifacts/result.tar.gz
hyperlattice remote pull builder artifacts/result.tar.gz ./result.tar.gz
hyperlattice remote tunnel builder --local 3000:localhost:3000
hyperlattice remote bootstrap builder
hyperlattice remote shell builder
hyperlattice remote doctor builder --json
hyperlattice remote list --json
```

Only use `--forward-agent` with trusted workspaces: while forwarding is active, processes with sufficient remote access can use the local agent's keys without copying those keys to the workspace. Agent forwarding is off by default and is useful for operations such as cloning private repositories inside a cloud VM.

`remote vm create` provisions an Ubuntu VM through Multipass, generates a dedicated SSH key under the Hyperlattice config directory when `--identity` is not supplied, authorizes that key with cloud-init, waits for SSH and first-boot cloud-init completion, and registers the VM as a cloud workspace in one step. `--image`, `--cpus`, `--memory`, `--disk`, and `--timeout` control the machine, while repeatable `--package <name>` options install apt packages during first boot. Repeatable `--network <spec>` options pass Multipass network definitions, and `--bridged` exposes the VM on the host network bridge when the local driver supports it. `--spec <file>` can load those create options from a reusable TOML VM spec, with relative key/setup-script paths resolved beside the spec. `--dry-run` prints the resolved fleet plan as JSON and validates names, resources, packages, networks, and registration collisions without creating VMs. `hyperlattice remote vm mount <name> <source> [target]` shares a host directory with a VM, `unmount` removes that share, and `copy <source> <destination>` transfers files using `name:/path` VM endpoints; `--reuse` adopts and starts an existing Multipass VM, while `--force` replaces only the saved workspace registration. `--count <n>` provisions a fleet in parallel, naming multi-VM fleets `<name>-1` through `<name>-n` so they can be targeted together by fleet commands; `--jobs <n>` limits simultaneous provisioning (default 4). `--bootstrap` installs the current Hyperlattice executable in each VM after registration, and `--script <file>` also streams a local setup script into the remote shell, making a newly created VM immediately ready for `remote agent` or `remote run`. `remote vm images [filter]` and `remote vm networks` discover launch images and host networks (add `--json` for Multipass JSON); `remote vm start`, `stop`, `restart`, and `suspend` accept one or more VM names for fleet-wide power control, while `status` and `delete` manage individual lifecycle state; `wait` accepts one or more VM names and checks them concurrently (default `--jobs 4`), reuses each registered workspace SSH user/key, waits for first-boot cloud-init unless `--skip-cloud-init` is passed, and can print `--json` for automation, while `remote vm list` shows all Multipass instances with their workspace registration. Deletion also removes the workspace registration after Multipass accepts the delete operation, and `--purge` permanently purges deleted VMs. Multipass and `ssh-keygen` must be installed locally.

`remote vm run` creates a disposable VM, prepares its workspace, optionally syncs the local folder, runs the command after `--`, downloads results when requested, and removes the VM plus its workspace registration whether the command succeeds or fails. It accepts the same image, resource, package, network, bootstrap, spec, environment, and timeout controls needed for one-shot cloud jobs; `--name` chooses the base for the generated `hl-job-*` name; a unique suffix is always added so overlapping jobs cannot clean up each other's VMs. Pass `--agent <prompt>` to bootstrap Hyperlattice, install the supported agent CLIs and their Node.js runtime dependencies, and run a cloud agent instead of a shell command; arguments after `--` then become extra `hyperlattice exec` options. `--count <n>` runs the same command or agent across a disposable fleet in parallel, with `--jobs` limiting concurrency and `HL_VM_NAME`, `HL_VM_INDEX` (1-based), and `HL_VM_COUNT` injected for sharding; fleet output interleaves, and `--download` is rejected because multiple VMs cannot safely write the same local folder. Cloud agents need credentials supplied explicitly, preferably through `--env-file` rather than command-line secrets. `--purge` also permanently purges deleted Multipass VMs and must be used carefully because Multipass purge is global.

A VM spec is reusable infrastructure-as-code for local cloud workers:

```toml
image = "lts"
cpus = 4
memory = "4G"
disk = "20G"
count = 3
jobs = 4
packages = ["git", "ripgrep"]
bootstrap = true
bootstrap_script = "setup.sh"
timeout_seconds = 120
```

`remote vm clone <source> <name>` copies a stopped registered VM, starts the copy, waits for SSH, and registers it with the source workspace's user, key, path, and connection options, making golden-image workers inexpensive to duplicate. `remote vm snapshot` records a stopped VM with optional Multipass snapshot names and comments; `remote vm restore` requires `--destructive` because restoration discards the VM's current state.

`remote bootstrap` copies the current Hyperlattice executable to `~/.local/bin/hyperlattice` when the remote operating system and architecture match; otherwise it installs a matching release artifact with checksum verification, then verifies that it starts. `remote agent` runs that bootstrapped executable in the workspace; forward extra `hyperlattice exec` options after `--`. Use `remote run` without `--sync` when the workspace is already present. Pass `--` before the command so local shell options are never consumed by Hyperlattice. `remote push` and `remote pull` copy files or folders with `rsync`; relative remote paths resolve inside the workspace. `remote snapshot <name> <output.tar.gz>` streams a compressed backup of the whole remote workspace to a local file, with repeatable `--exclude` tar patterns and `--force` for replacement. `remote tunnel` forwards ports through SSH with repeatable `--local` and `--remote` rules and stays connected until interrupted.

## Controls

| Input | Action |
| --- | --- |
| `Enter` | Send the prompt, or steer the running turn |
| `Tab` | Queue the prompt during a turn |
| `Alt+Enter`, `Shift+Enter`, or `Ctrl+J` | Insert a line break |
| `Up` and `Down` | Move between lines or recall prompts at the ends of the draft |
| `Ctrl+A` and `Ctrl+E` | Move to the start or end of the current line |
| `Ctrl+K`, `Ctrl+U`, and `Ctrl+W` | Delete to the end of the line, start of the line, or previous word |
| `Esc` | Close a menu, decline a permission request, or interrupt a turn |
| `Ctrl+C` | Close a menu, interrupt a turn, or clear an idle draft |
| `Ctrl+D` or `Ctrl+Q` | Exit from an empty, idle prompt with `Ctrl+D`. Exit from any pane with `Ctrl+Q`. |
| `/` | List commands such as `/new`, `/resume`, `/model`, and `/permissions` |
| `Alt+P` and `Shift+Tab` | Open the model or permission picker |
| `Ctrl+P` or `Ctrl+Shift+P` | Search commands, projects, sessions, and settings. Use `Ctrl+Shift+P` when the shell has focus. |
| `Ctrl+B` or `«` | Hide the session sidebar. `Ctrl+B` or `≡` shows it again |
| `/spawn [command]` | Add a shell or agent pane. The command can be any agent CLI, for example `/spawn codex --model codex-small` |
| `Ctrl+Shift+G` or `/grid <count>` | Split the right side into a grid of chats sized to the available space. `/orchestrate [pane]` marks a pane as the controller |
| `Ctrl+Alt+D` | Split with a shell |
| `/terminal` | Open a regular shell terminal tab |
| `/research <topic>` | Ask for a research brief using LaTeX and diagrams where useful |
| `Alt+G` or `/diff` | Review Git changes in the active session's workspace |
| `F6` and `Shift+F6` | Move focus between the chats list, the main chat and each split pane |
| `Esc` in the chats list or history | Go back to the prompt |
| `?` on an empty prompt | Show every shortcut |
| Mouse | Click a pane to focus it, click a chat to open it, click the usage meter, or scroll. Drag across the conversation to select text and copy it. A selected equation or diagram copies as its LaTeX or Mermaid source |

The pill at the bottom left names the focused pane, and the hints next to it list that pane's keys. The focused pane also has a highlighted edge.

Use `--config-dir` and `--data-dir` to keep a demo run separate from your usual settings. For a repeatable setup across machines, pass `--home` with one absolute folder that holds both config and data, or set `HYPERLATTICE_HOME`; `HYPERLATTICE_CONFIG_DIR` and `HYPERLATTICE_DATA_DIR` can override the two folders individually. Command-line flags take precedence over environment variables. To set your own keyboard shortcuts, edit `keybindings.toml` in the config directory.

Move settings to another machine without copying credentials:

```sh
hyperlattice export-settings settings.json
# copy settings.json to the other machine
hyperlattice import-settings settings.json
```

The export contains keybindings, preferences, themes and cached agent options; it never includes account profiles or credentials. Existing files are not replaced unless you pass `--force`.

## Connect usage accounts

Hyperlattice has five built-in slots: Codex Main, Codex Alt, Devin Main, Devin Alt and Claude Main. The sidebar lists only the slots that are signed in. If the sidebar is hidden, press `Ctrl+B`. The Main slots use your existing CLI logins. If `~/.codex-alt` holds a Codex login, Codex Alt uses it automatically. An explicit `--data-dir`, `--home`, `HYPERLATTICE_DATA_DIR` or `HYPERLATTICE_HOME` starts with separate profiles.

Type `/accounts`, press `Ctrl+U`, or click the usage meter to open **Accounts & usage**. To connect a signed-out slot, choose **+ Add account**. Signed-out slots are listed at the top as "Sign in to …". Choose one of these ways to connect:

| Method | Accounts | What happens |
| --- | --- | --- |
| Sign in with the official CLI | Codex, Devin | Hyperlattice hands the terminal to `codex login --device-auth` or `devin auth login`. A device code works in any browser, so the Alt login cannot land on your Main browser session |
| Sign in with the browser | Codex, Devin | Opens the sign-in page and copies the link. If the browser picks the wrong account, paste the link into a private window |
| Use an existing profile folder | Codex | Points the slot at a Codex home that already has a login, such as `~/.codex-alt` |
| Paste an API key or token | Devin | Saves a Devin key or session token in this slot's profile, the same key that `WINDSURF_API_KEY` takes |

For Devin Alt, the CLI method moves your Devin Main login aside while `devin auth login` runs. When it finishes, Hyperlattice moves the new login into the Alt profile and restores Main. If Hyperlattice stops in the middle, it restores Main the next time it starts.

You can also run `hyperlattice login codex-alt` or `hyperlattice login devin-alt` from your shell. That command prints the sign-in link. Run `hyperlattice usage` to print every account's quota windows without opening the UI; add `--json` for newline-delimited JSON, `--account <name>` to filter by account or provider, or `--spend` to include tokens used in the last 5 hours and 7 days.

List imported projects and their session counts with `hyperlattice projects`; add `--json` for newline-delimited JSON with project id, name, root, total, active, and archived session counts.

List the model and reasoning-effort choices each account exposes with `hyperlattice models`. Plain output is tab-separated account/provider/model/label/model-efforts; use `--json` for newline-delimited JSON and `--account <slug-or-provider>` to filter it. Each JSON model carries the effort choices known for that model. The separate account-level `efforts` array is the cached list most recently reported for the account's selected model; it can be empty until the agent reports capabilities and is not valid for every model.

**Accounts & usage** shows each signed-in account with its plan, its usage windows, reset times and the tokens it used in the last 5 hours and 7 days. Press `Enter` to sign in again, `X` to sign out, `D` to remove an added account and `R` to refresh. The sidebar shows each account's highest usage percentage and when that limit resets. A tilde marks a stale reading. A reset time appears only when the window has usage and the provider reports when it resets. Usage refreshes every five minutes.

Codex usage needs the Codex CLI. Devin usage needs the Devin CLI and `curl`. It uses the same account status service as the Devin CLI. Claude shows token counts from its session logs but no limit windows.

## Command bar

The bottom row inside the prompt box shows the model, reasoning effort and speed, and reminds you that `Alt+Enter` adds a line. Nothing is drawn under the prompt box. Click an item to change it. Type `/statusline` to choose which items appear and in what order. You can add the account, mode, approvals, the model with its reasoning level, tokens used, context used, the 5-hour and weekly limits, the Git branch, the working folder and the goal. `Space` shows or hides an item, `Left` and `Right` move it, and `Enter` saves.

## Split screen

`/spawn` opens a shell pane on the right half of the window; `/spawn <command>` starts any CLI or coding agent there, such as `/spawn codex --model codex-small` or `/spawn claude --model sonnet`. The top right corner of the header shows the `/spawn` hint, and clicking it does the same. `/terminal` remains a shorthand for a plain shell. Type in an empty Hyperlattice chat pane to start a new chat there, or pick a chat in the sidebar to open it in the pane you focused last. Drag the line between the main chat and the panes to resize them. Narrow windows place the split below the chat instead.

Split the focused pane to the right with `Ctrl+D` or below with `Ctrl+Shift+D`. `Ctrl+Shift+G` asks how many chats you want and arranges them in a grid. `/spawn` is not limited to the number of panes that fit comfortably; dense grids shrink to the available space. `Ctrl+Alt+D` or the **+ Shell** button opens a shell instead. Drag a divider between panes to resize them. Use `Ctrl+Alt+Arrow` to move between neighboring panes. `Ctrl+Shift+Z` zooms the focused pane or restores the layout. `Ctrl+W` closes the focused shell. `Alt+Shift+F` searches shell scrollback, `Ctrl+Shift+C` copies the visible shell text, and `Ctrl+Shift+K` clears the focused shell buffer. `Ctrl+Shift+B` hides the main chat so the panes fill the window.

`/orchestrate` marks the focused pane as the orchestrator, `/orchestrate <number>` chooses a pane, and `/orchestrate off` clears the role. When the orchestrator is a shell, its keystrokes and pasted input fan out to the other shell panes. `/broadcast <command>` sends one command to every worker shell in every terminal tab while skipping the orchestrator. When the orchestrator is a Hyperlattice chat, prompts submitted to it are also sent to the other chat panes in that split. Focus any chat pane and use `/model <name>` to change only that pane's model; shell panes can launch a different model directly through `/spawn <agent-command>`.

## Review Git changes

Start Hyperlattice in a Git working tree and run `/diff`. Choose a file with the arrow keys and press `Enter` to read its patch. The viewer shows staged, unstaged, and untracked changes. Press `r` to refresh or `Esc` to go back.
