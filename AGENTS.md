# Hyperlattice agent notes

The plan is `IMPLEMENTATION_PLAN.md`. Read the section for the phase you work on before you write code.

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

Sending a message in the live engine emits `EngineEvent::Launch`. `runtime.rs` pauses its input reader, leaves the alternate screen, runs the CLI with inherited stdio, then restores the screen and sends `EngineCommand::LaunchEnded`. The pty test `sending_a_prompt_hands_the_terminal_to_the_cli_and_comes_back` covers this with a fake `codex` script on `PATH`.

Review a changed snapshot with `cargo insta review`, or accept all of them with `INSTA_UPDATE=always cargo test`.

## Workspace

| Crate | Path | Holds |
| --- | --- | --- |
| `hl-core` | `crates/core` | Domain types and the engine protocol. No IO |
| `hl-engine` | `crates/engine` | `EngineHandle`, the live engine in `live.rs`, account profiles, usage and login in `accounts/`, chat import in `history/`, and the fake engine in `fake/` |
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
| `transcript` | `Transcript::{apply, push_user, pending_permission, answer_permission}`, `State: Default`, `Msg::{Command, Key, Mouse, SessionChanged, Follow}`, `commands`, `update`, `view` |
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
| `layout` | `LayoutInput`, `Layout`, `FooterLabels`, `compute` |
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
- Snapshot tests use `insta` with ratatui's `TestBackend`.
