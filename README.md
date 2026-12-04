# Hyperlattice

Hyperlattice is a terminal hub for coding agents. It lists your real Codex, Claude Code and Devin chats in one sidebar, shows each chat's history, and tracks usage for every signed-in account, including Alt accounts.

When you send a message, Hyperlattice runs that account's agent in the background and streams the reply into the chat. Type `/cli` to open the chat in the agent's own CLI instead. When you exit the CLI, you come back and the chat shows the new turns.

## Run

Install Hyperlattice from the repository root with Rust 1.95 or newer.

```sh
cargo install --locked --path crates/tui
```

With Cargo's bin directory on your `PATH`, start Hyperlattice from any directory in an interactive terminal.

```sh
hyperlattice
```

To launch a development build from the repository root, use Cargo.

```sh
cargo run -p hyperlattice
```

Hyperlattice opens a new chat in the folder you start it from. If that folder is a system folder, such as `C:\Windows\System32` or a drive root, it opens your home folder instead and says so.

Pick an earlier chat in the sidebar to read it, or type a message and press `Enter` to continue it in its CLI. Press `?` on an empty prompt to see every shortcut. Use `/quit` to leave.

Hyperlattice imports the 200 most recent chats from each store:

| Agent | Store |
| --- | --- |
| Codex | `sessions/` in each account's Codex home, such as `~/.codex` and `~/.codex-alt` |
| Claude Code | `~/.claude/projects` |
| Devin | `sessions.db` in the Devin CLI data folder |

`hyperlattice --engine fake` runs the demo engine with sample chats instead.

Export a chat without opening the interface:

```sh
hyperlattice export <session-id> transcript.md
hyperlattice export <session-id> transcript.html
hyperlattice export <session-id> transcript.jsonl
hyperlattice export <session-id> -  # Markdown on standard output
```

The output extension selects Markdown, HTML, or JSON Lines, matching the interactive `/export` command. Use `@last` instead of a session id to export the most recently updated chat. Add `--format markdown`, `--format html`, or `--format jsonl` to override the extension, especially when writing to standard output.

Export every non-archived chat into a folder with `hyperlattice export-all <folder>`, or list session ids after the folder to export only those chats (including archived chats selected explicitly). It loads up to eight transcripts at a time by default (`--jobs` adjusts the limit), names files from the title and session id, and prints tab-separated `session id`/`path` rows; add `--json` for machine-readable rows, `--format html` or `--format jsonl` for another format, `--archived` to include archived chats, and `--account` or `--project` to filter by the same case-insensitive account/provider and project/id/folder selectors as `hyperlattice sessions`.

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
| `Ctrl+T` | Open or close the split screen |
| `Ctrl+Shift+G` or `/grid <count>` | Split the right side into a grid of chats sized to the available space |
| `Ctrl+Alt+D` | Split with a shell |
| `/terminal` | Open a regular shell terminal tab |
| `/research <topic>` | Ask for a research brief using LaTeX and diagrams where useful |
| `Alt+G` or `/diff` | Review Git changes in the active session's workspace |
| `F6` and `Shift+F6` | Move focus between the chats list, the main chat and each split pane |
| `Esc` in the chats list or history | Go back to the prompt |
| `?` on an empty prompt | Show every shortcut |
| Mouse | Click a pane to focus it, click a chat to open it, click the usage meter, or scroll. Drag across the conversation to select text and copy it. A selected equation or diagram copies as its LaTeX or Mermaid source |

The pill at the bottom left names the focused pane, and the hints next to it list that pane's keys. The focused pane also has a highlighted edge.

Use `--config-dir` and `--data-dir` to keep a demo run separate from your usual settings. To set your own keyboard shortcuts, edit `keybindings.toml` in the config directory.

## Connect usage accounts

Hyperlattice has five built-in slots: Codex Main, Codex Alt, Devin Main, Devin Alt and Claude Main. The sidebar lists only the slots that are signed in. If the sidebar is hidden, press `Ctrl+B`. The Main slots use your existing CLI logins. If `~/.codex-alt` holds a Codex login, Codex Alt uses it automatically. An explicit `--data-dir` starts with separate profiles.

Type `/accounts`, press `Ctrl+U`, or click the usage meter to open **Accounts & usage**. To connect a signed-out slot, choose **+ Add account**. Signed-out slots are listed at the top as "Sign in to …". Choose one of these ways to connect:

| Method | Accounts | What happens |
| --- | --- | --- |
| Sign in with the official CLI | Codex, Devin | Hyperlattice hands the terminal to `codex login --device-auth` or `devin auth login`. A device code works in any browser, so the Alt login cannot land on your Main browser session |
| Sign in with the browser | Codex, Devin | Opens the sign-in page and copies the link. If the browser picks the wrong account, paste the link into a private window |
| Use an existing profile folder | Codex | Points the slot at a Codex home that already has a login, such as `~/.codex-alt` |
| Paste an API key or token | Devin | Saves a Devin key or session token in this slot's profile, the same key that `WINDSURF_API_KEY` takes |

For Devin Alt, the CLI method moves your Devin Main login aside while `devin auth login` runs. When it finishes, Hyperlattice moves the new login into the Alt profile and restores Main. If Hyperlattice stops in the middle, it restores Main the next time it starts.

You can also run `hyperlattice login codex-alt` or `hyperlattice login devin-alt` from your shell. That command prints the sign-in link.

**Accounts & usage** shows each signed-in account with its plan, its usage windows, reset times and the tokens it used in the last 5 hours and 7 days. Press `Enter` to sign in again, `X` to sign out, `D` to remove an added account and `R` to refresh. The sidebar shows each account's highest usage percentage and when that limit resets. A tilde marks a stale reading. A reset time appears only when the window has usage and the provider reports when it resets. Usage refreshes every five minutes.

Codex usage needs the Codex CLI. Devin usage needs the Devin CLI and `curl`. It uses the same account status service as the Devin CLI. Claude shows token counts from its session logs but no limit windows.

## Command bar

The bottom row inside the prompt box shows the model, reasoning effort and speed, and reminds you that `Alt+Enter` adds a line. Nothing is drawn under the prompt box. Click an item to change it. Type `/statusline` to choose which items appear and in what order. You can add the account, mode, approvals, the model with its reasoning level, tokens used, context used, the 5-hour and weekly limits, the Git branch, the working folder and the goal. `Space` shows or hides an item, `Left` and `Right` move it, and `Enter` saves.

## Split screen

`Ctrl+T` opens a split on the right half of the window. The top right corner of the header says so, and clicking that hint does the same. Each new pane is a Hyperlattice chat with only its conversation and prompt. Type in an empty pane to start a new chat there, or pick a chat in the sidebar to open it in the pane you focused last. Drag the line between the main chat and the panes to resize them. Narrow windows place the split below the chat instead.

Split the focused pane to the right with `Ctrl+D` or below with `Ctrl+Shift+D`. `Ctrl+Shift+G` asks how many chats you want and arranges them in a grid. `Ctrl+Alt+D`, the **+ Shell** button or `/terminal` opens a shell instead. Drag a divider between panes to resize them. Use `Ctrl+Alt+Arrow` to move between neighboring panes. `Ctrl+Shift+Z` zooms the focused pane or restores the layout. `Ctrl+W` closes the focused shell. `Alt+Shift+F` searches shell scrollback, `Ctrl+Shift+C` copies the visible shell text, and `Ctrl+Shift+K` clears the focused shell buffer. `Ctrl+Shift+B` hides the main chat so the panes fill the window.

## Review Git changes

Start Hyperlattice in a Git working tree and run `/diff`. Choose a file with the arrow keys and press `Enter` to read its patch. The viewer shows staged, unstaged, and untracked changes. Press `r` to refresh or `Esc` to go back.
