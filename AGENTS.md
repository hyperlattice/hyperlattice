# Hyperlattice agent notes

## Commands

Run these from the repository root. All four must pass before you commit.

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p hyperlattice
```

`cargo run -p hyperlattice` starts the UI against the live engine. It imports real Codex, Claude Code and Devin chats and reads real usage. `--engine fake` starts the demo engine instead. `Ctrl+Q` quits. Pass `--config-dir` and `--data-dir` to keep a test run away from your real settings. An explicit `--data-dir` also stops the live engine from adopting your existing CLI logins and chat stores.

To look at the UI without an interactive terminal, print one frame as text. The arguments are the width, the height, then keys to press in order. `text:` types a string.

```
cargo run -q -p hyperlattice --example frame -- 100 30 ctrl+p text:new
```

`crates/tui/tests/pty_smoke.rs` starts the real binary in a pseudo terminal, presses keys and reads the screen. Extend it when you add behavior that only the real terminal can prove.

The `frame` example and `crate::testing::booted` use the fake engine's fixture. To check the live engine against real data, spawn `hl_engine::live::spawn` with `adopt: true` and a temporary data directory, feed its events into `app::update`, send the `Effect::Engine` commands back, then `render`.

Sending a message never leaves Hyperlattice. The live engine runs each chat as a child process and streams its events into the transcript: `codex app-server` through `codex_app.rs`, and ACP through `acp.rs` for `devin acp` and the Claude adapter (`claude-agent-acp` on `PATH`, else `npx -y @agentclientprotocol/claude-agent-acp` at the version pinned in `live.rs`). `agent.rs` holds the shared session controls and the process spawn. Engine tests pass their own `Connector`, so they never start a real CLI. The pty test `sending_a_prompt_streams_the_reply_inside_hyperlattice` puts a fake `codex` on `PATH` that runs the test binary as an app-server.

A new chat starts its agent right away (`Live::start_agent` with `warm: true`, from `CreateSession`, `CreateWorktreeSession` and `SwitchAccount`), so the model, effort and mode pickers hold the agent's real lists and the status bar shows its real model and effort before the first prompt. A warm start that fails stays silent; the first prompt starts the agent again and reports the error. There are no placeholder model or effort lists for Codex and Claude: the lists come from Codex `model/list` (efforts per model, re-sent when the model changes) and from the ACP `model` and `thought_level` config options, and `live.rs` saves them to `agent-options.json` in the data directory so the next run shows them immediately.

`spend.rs` adds up the tokens each Codex and Claude account spent in the last 5 hours and 7 days from the session logs, reading only what was appended since the last pass, and emits `EngineEvent::TokenSpend`. Devin does not log tokens, so it has no reading. `settings/usage.rs` draws the Accounts & usage page. It is the only account screen, and it holds sign-in actions, usage bars, reset times and tokens for every signed-in account. `usage.open`, `accounts.open`, the header meter and the sidebar usage rows all open it. Signed-out accounts are hidden everywhere. `Model::signed_in` decides which accounts count as signed in, and the Add account picker offers sign-in for the hidden ones. `ui::reset_at` shows a reset time only when the window has usage and the time is still in the future, so the UI never invents a number.

Split-screen panes are Hyperlattice chats, not shells. They open side by side on the right half. The bottom placement is only a fallback for narrow windows. Dragging the divider sets `Prefs::side_chat_width`. `Ctrl+Shift+G` asks how many chats to show. `terminal.rs` owns the pane tree, each pane's `PaneKind` and the chat bound to it. Only `terminal.splitShell` (`Ctrl+Alt+D`, the `+ Shell` button), `terminal.newShell` (`/shell`), `terminal.spawn` and `!` commands open shells. `app.rs` keeps one live transcript and composer. They belong to the target surface: the main chat column, or the chat pane you last focused. `model.active` is always the target's chat, so a sidebar pick lands in the focused pane. `retarget` moves the live parts between surfaces, and `reconcile` runs after every update to keep the pane binding, the target and the focus consistent. Other surfaces render from idle states with their own `ViewCx::active`. `layout::surface` lays out the chat inside a pane.

The prompt box's bottom row is the only status bar. `composer::bar` lays it out: the `/statusline` items on the left (model, effort and speed by default, with `default model` and `default effort` until the agent reports real values), then any run status and the `Alt+Enter new line` hint on the right. When the composer is framed, `layout::compute` reserves no footer row, so nothing is drawn under the prompt box. The header's top right ends with a clickable `Ctrl+T to split` hint read from the keymap. Speed reaches ACP agents that advertise a `speed` config option (Claude's fast mode). The Codex client stores it but does not send it yet.

While the target chat's status is `SessionStatus::Running`, the transcript ends with a `thinking.` / `thinking..` / `thinking...` row (`render::thinking`). The dots advance every `THINKING_FRAME_MS` of `model.now`, so tests drive them with `Action::Tick`. The row is `Fold::Thinking`: clicking it or pressing Enter on it lists the current turn's tool, shell and subagent commands.

`agent::auto_approval` decides which permission requests the chosen permission mode answers without asking: `bypass` and `full-access` approve everything, and `accept-edits` approves edits. `acp.rs` and `codex_app.rs` apply it to new requests, and also to waiting ones when the mode changes mid-turn. A waiting request answered this way is reported as `AgentEvent::PermissionResolved`. `Alt+A` opens the permission picker from a waiting prompt too.

Prompts typed in the composer are saved to `prompt-history.jsonl` in the data directory, so each `--data-dir` profile keeps its own history. `prompt_history.rs` owns the file: one JSON object per line, created with mode 0600 on Unix, at most 1000 entries of 16 KiB each, and compacted once it passes 512 KiB. The composer emits `Effect::AppendPromptHistory` and `Effect::ClearPromptHistory`, and `runtime.rs` loads the file at startup into `composer::Msg::PromptHistoryLoaded`. `Up` walks the chat's own prompts first and then the saved ones, and `Ctrl+R` searches both. Input that starts with a space, bare slash commands such as `/stop`, and everything sent while `composer.togglePromptHistory` has turned `Prefs::save_prompt_history` off are never written. `composer.clearHistory` deletes the file. `crate::testing` starts with saving off, so tests turn it on with `composer.togglePromptHistory`.

Only `EngineCommand::OpenInCli` and terminal sign-in emit `EngineEvent::Launch`. `runtime.rs` pauses its input reader, leaves the alternate screen, runs the CLI with inherited stdio, then restores the screen and sends `EngineCommand::LaunchEnded`.

Hyperlattice captures the mouse, so the terminal cannot select text itself. Dragging in the transcript selects rows and copies them on release; `app.rs` routes every mouse event to the transcript while `transcript::is_selecting` is true. A `render::Row` whose `copy` is set copies that text instead of what it shows, so rendered math copies as LaTeX and a drawn flowchart as its Mermaid fence. `enter_modes` in `runtime.rs` sets the window title to Hyperlattice. Start background CLIs with `hl_engine::process::command` or `blocking_command`: on Windows they get their own hidden console, so a CLI that renames its console (Claude Code sets "claude") cannot rename the Hyperlattice window. Only the inherited-stdio launch in `runtime.rs` shares the console.

## Workspace

| Crate | Path | Holds |
| --- | --- | --- |
| `hl-core` | `crates/core` | Domain types and the engine protocol. No IO |
| `hl-engine` | `crates/engine` | `EngineHandle`, the live engine in `live.rs`, in-app agent clients in `agent.rs`, `acp.rs` and `codex_app.rs`, account profiles, usage and login in `accounts/`, chat import in `history/`, and the fake engine in `fake/` |
| `hyperlattice` | `crates/tui` | The UI library and the binary |

The UI depends on `hl-core` and `hl-engine` only. It sends `EngineCommand` values and receives `EngineEvent` values. Both types must stay serializable.

## Rules for UI code

1. `app::update` is pure. It changes `AppState` and returns `Effect` values. Only `runtime.rs` performs IO. If a module needs IO, add an `Effect` variant and handle it in `runtime.rs`.
2. A module's `update` returns follow-up `Action` values. It does not call another module.
3. Widgets take colors from `Theme` roles in `theme.rs`. No literal `Color` values outside `theme.rs`.
4. Every user action is a command id. Keys, the palette, the slash menu and context menus dispatch `Action::Command`. A module owns the commands in its namespace, lists them in its `commands()` function and handles them in its `update`. `app.rs` owns `app`, `session`, `project`, `turn`, `permission`, `focus`, `usage` and `accounts`.
5. `layout::compute` is the only code that decides which parts are visible and where they go. Read the result from `cx.layout`.
6. The UI never branches on a provider's name. It reads `Capabilities`.
7. A session and a usage row refer to an `AccountId`, never to a bare `ProviderId`.
8. Do not add or remove code comments.

## Module contract

`app.rs` calls each module through the functions below. You can change everything inside a module. Keep these names and signatures, because `app.rs` and other modules compile against them.

| Module | Functions `app.rs` calls |
| --- | --- |
| `sidebar` | `State: Default`, `Msg::{Command, Key, Mouse, Reveal}`, `commands`, `update`, `view`, `view_overlay`, `captures_input`, `is_open`, `apply_prefs`, `write_prefs` |
| `header` | `Msg::Mouse`, `update`, `view` |
| `transcript` | `Transcript::{apply, push_user, pending_permission, answer_permission}`, `State: Default`, `Msg::{Command, Key, Mouse, SessionChanged, Follow}`, `commands`, `update`, `view`, `is_selecting` |
| `composer` | `State: Default`, `Msg::{Command, Key, Mouse, Paste, TurnEnded, Attach, Picked}`, `commands`, `update`, `view`, `view_footer`, `view_overlay`, `captures_input`, `is_empty`, `height`, `queued` |
| `palette` | `State: Default`, `Msg::{Command, Key, Mouse, Paste}`, `commands`, `update`, `view_overlay`, `captures_input` |
| `picker` | `Spec`, `Kind`, `Item`, `Purpose`, `SettingKind`, `State: Default`, `Msg::{Open, Close, Key, Mouse, Paste}`, `update`, `view_overlay`, `captures_input` |
| `terminal` | `State::new(ActionSender)`, `Msg::{Command, Key, Mouse, Paste, Layout}`, `commands`, `update`, `view`, `is_open`, `preferred_height` |
| `settings` | `Page`, `State: Default`, `Msg::{Command, Open, Key, Mouse, Paste, Picked}`, `commands`, `update`, `view_overlay`, `captures_input`, `apply_prefs`, `write_prefs` |
| `notices` | `State: Default`, `Msg::{Push, Tick, Command, Mouse}`, `commands`, `update`, `view_overlay` |
| `help` | `State: Default`, `Msg::{Command, Key, Mouse}`, `commands`, `update`, `view_overlay`, `captures_input` |
| `theme` | `Role`, `Theme::{dark, load, available, color, fg, bg, pair}` |
| `clipboard` | `Clip`, `read`, `read_text`, `copy_text` |
| `keymap` | `KeyCombo` and `When` with `parse` and `Display`, `WhenContext`, `Binding`, `Keymap::{defaults, load, resolve, key_for, bindings}` |
| `commands` | `Command`, `CommandSpec`, `Registry::{builtin, specs, get, register}` |
| `layout` | `LayoutInput`, `Layout`, `compute` |
| `prefs` | `Prefs::{load, save}` |
| `paths` | `Paths`, `Launch`, `launch_dir`, `is_system_dir`, `display` |

Signatures:

```rust
pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action>;
pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer);
pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer);
pub fn captures_input(state: &State) -> bool;
pub fn commands() -> Vec<CommandSpec>;
```

How input reaches a module:

- A key goes first to the first module whose `captures_input` returns true, in this order: help, settings, palette, picker, sidebar, composer, review. Return true only while a modal part such as a menu is open. A key bound to `app.quit` skips this step.
- Otherwise the keymap resolves the key to a command. If no rule matches, the key goes to the focused pane as `Msg::Key`.
- A mouse event goes to the capturing module, or to the pane under the pointer as `Msg::Mouse`. Find your own area in `cx.layout`.
- `view_overlay` receives the whole screen and draws above every pane.
- `app::view` never calls a view with an empty area. A view must still stay inside its area at every size, because writing outside the buffer panics. `ui::panel` returns `None` when a bordered panel has no room inside. The test `no_terminal_size_panics_with_any_overlay_open` in `app.rs` sweeps sizes. Add your overlay's key to it.

Shared helpers:

- `Action::OpenPicker(picker::Spec)` opens a list or a one-line input. The answer returns as `Action::Picked`. Use `Purpose::Module { owner, tag }` to get the answer back in your own module as `Msg::Picked`.
- `Action::Notify(Notice)` shows a toast.
- `Action::Effect(Effect::Engine(..))` sends a command to the engine.
- `Action::Effect(Effect::LoadTheme(name))` loads a theme and applies it. `cx.themes` lists the theme names.
- `Action::Effect(Effect::ReadClipboard)` reads the clipboard. Text arrives as a paste. An image arrives in the composer as `Msg::Attach`.
- `app.rs` sends `terminal::Msg::Layout` each time the terminal drawer's area changes, including when it opens and closes.
- `Action::Effect(Effect::SavePrefs)` saves `Prefs`. `app.rs` builds them from each module's `write_prefs`.
- `crate::testing` has `booted(width, height)`, `press`, `type_text` and `render` for tests. `booted` loads the fake engine's fixture: four accounts, two of them Codex, three projects and seventeen sessions.

## Tests

- Test behavior through `app::update`, a module's `update`, or the rendered text. Do not assert on private fields.
- Each pure module has unit tests in its own file.
- Rendered UI tests use ratatui's `TestBackend`.
