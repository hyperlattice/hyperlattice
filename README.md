# Hyperlattice

Hyperlattice is a terminal hub for coding agents. It lists your real Codex, Claude Code and Devin chats in one sidebar, shows each chat's history, and tracks usage for every Codex and Devin account, including Alt accounts.

When you send a message, Hyperlattice hands the whole terminal to that account's own CLI, such as `codex resume`, `claude --resume` or `devin -r`. When you exit the CLI, you come back and the chat shows the new turns. Hyperlattice does not stream agent replies itself yet.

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

## Controls

| Input | Action |
| --- | --- |
| `Enter` | Send the prompt or queue it during a turn |
| `Shift+Enter`, `Alt+Enter`, or `Ctrl+J` | Insert a line break |
| `Up` and `Down` | Move between lines or recall prompts at the ends of the draft |
| `Ctrl+A` and `Ctrl+E` | Move to the start or end of the current line |
| `Ctrl+K`, `Ctrl+U`, and `Ctrl+W` | Delete to the end of the line, start of the line, or previous word |
| `Esc` | Close a menu, decline a permission request, or interrupt a turn |
| `Ctrl+C` | Close a menu, interrupt a turn, or clear an idle draft |
| `Ctrl+D` or `Ctrl+Q` | Exit from an empty, idle prompt with `Ctrl+D`. Exit from any pane with `Ctrl+Q`. |
| `/` | List commands such as `/new`, `/resume`, `/model`, and `/permissions` |
| `Alt+P` and `Shift+Tab` | Open the model or permission picker |
| `Ctrl+P` or `Ctrl+Shift+P` | Search commands, projects, sessions, and settings. Use `Ctrl+Shift+P` when the shell has focus. |
| `Ctrl+B` | Toggle the session sidebar |
| `Ctrl+T` | Toggle the local shell drawer |
| `Alt+G` or `/diff` | Review Git changes in the active session's workspace |
| `F6` and `Shift+F6` | Move focus between the chats list, history, prompt and shell |
| `Esc` in the chats list or history | Go back to the prompt |
| `?` on an empty prompt | Show every shortcut |
| Mouse | Click a pane to focus it, click a chat to open it, click a header button, or scroll |

The pill at the bottom left names the focused pane, and the hints next to it list that pane's keys. The focused pane also has a highlighted edge.

Use `--config-dir` and `--data-dir` to keep a demo run separate from your usual settings. To set your own keyboard shortcuts, edit `keybindings.toml` in the config directory.

## Connect usage accounts

The sidebar shows Codex Main, Codex Alt, Devin Main, and Devin Alt. If the sidebar is hidden, press `Ctrl+B`. The Main slots use your existing Codex and Devin CLI logins. If `~/.codex-alt` holds a Codex login, Codex Alt uses it automatically. An explicit `--data-dir` starts with separate profiles.

Type `/accounts` or click **Accounts**, select a slot, and press `Enter`. Choose one of these ways to connect:

| Method | Accounts | What happens |
| --- | --- | --- |
| Sign in with the official CLI | Codex, Devin | Hyperlattice hands the terminal to `codex login --device-auth` or `devin auth login`. A device code works in any browser, so the Alt login cannot land on your Main browser session |
| Sign in with the browser | Codex, Devin | Opens the sign-in page and copies the link. If the browser picks the wrong account, paste the link into a private window |
| Use an existing profile folder | Codex | Points the slot at a Codex home that already has a login, such as `~/.codex-alt` |
| Paste an API key or token | Devin | Saves a Devin key or session token in this slot's profile, the same key that `WINDSURF_API_KEY` takes |

For Devin Alt, the CLI method moves your Devin Main login aside while `devin auth login` runs. When it finishes, Hyperlattice moves the new login into the Alt profile and restores Main. If Hyperlattice stops in the middle, it restores Main the next time it starts.

You can also run `hyperlattice login codex-alt` or `hyperlattice login devin-alt` from your shell. That command prints the sign-in link.

Click **Usage** or type `/status` to see each provider's usage windows and reset times. Press `R` to refresh. The sidebar shows the highest usage percentage for each account. A tilde marks a stale reading. The panel refreshes every five minutes.

Codex usage needs the Codex CLI. Devin usage needs the Devin CLI and `curl`. It uses the same account status service as the Devin CLI. Claude Code chats appear in the sidebar, but Hyperlattice does not read Claude usage yet.

## Shell tabs and splits

With the shell focused, use `Ctrl+N` to open a tab and `Ctrl+PageUp` or `Ctrl+PageDown` to switch tabs. Split the focused shell to the right with `Ctrl+D` or below with `Ctrl+Shift+D`. Use `Ctrl+Alt+Arrow` to move between neighboring panes. `Ctrl+Shift+Z` zooms the focused pane or restores the split layout. `Ctrl+W` closes the focused shell.

## Review Git changes

Start Hyperlattice in a Git working tree and run `/diff`. Choose a file with the arrow keys and press `Enter` to read its patch. The viewer shows staged, unstaged, and untracked changes. Press `r` to refresh or `Esc` to go back.
