# Hyperlattice implementation plan

Hyperlattice is a terminal UI that runs Codex, Claude Code and Devin from one window. Sessions are listed on the left and the active chat is on the right. A usage panel shows the subscription limits of every account you have signed in, including several accounts for the same provider.

Status: plan only. No code exists yet. Items marked "unverified" must be settled in Phase 0 before the phases that depend on them.

## Goals

- Chat with Codex, Claude Code and Devin through their own protocols, with streaming text, tool calls, diffs and permission prompts.
- Hold any number of accounts per provider, for example three Codex accounts and three Devin accounts, each with its own login, sessions and usage.
- Show usage for every account at once, with the same limit windows each CLI shows in its own usage screen.
- Keep several sessions running at the same time, across providers and accounts.
- Run on Windows Terminal, Ghostty, WezTerm and other modern terminals.
- Start from a complete base skeleton, described below, so every later phase adds behavior to a UI that already has its final shape.

## Non-goals

- Embedding each CLI's own screen in a pane. That is a terminal multiplexer and cannot produce a unified usage panel.
- Moving a session from one account to another. Each agent stores sessions inside its own account data.
- Automatic switching to another account when one reaches its limit. Account choice stays manual. Check each provider's terms before you use several accounts to extend one person's limits.

## Environment checked on 2026-11-29

| Tool | Version |
| --- | --- |
| codex-cli | 0.172.0 |
| Claude Code | 2.1.332 |
| devin | 3000.15.14 |
| rustc and cargo | 1.95.0 |
| Node | 24.11.1 |

## How each agent is driven

| Provider | Chat and sessions | Usage data | Account isolation |
| --- | --- | --- | --- |
| Codex | `codex app-server`, JSON-RPC over stdio: `thread/start`, `thread/resume`, `thread/list`, `turn/start` | `account/rateLimits/read` on the same connection | `CODEX_HOME` set to the account's profile directory |
| Claude | ACP through the `@agentclientprotocol/claude-agent-acp` adapter, version 0.113.0, as an npm package or a standalone executable | `GET https://api.anthropic.com/api/oauth/usage` with the OAuth token from the account's `.credentials.json` | `CLAUDE_CONFIG_DIR` set to the account's profile directory |
| Devin | `devin acp`, native ACP over stdio | Unverified. See risks | Unverified. See the Devin section below |

## Tech stack

| Area | Choice | Reason |
| --- | --- | --- |
| UI | `ratatui` 0.30 with `crossterm` | Works on Windows and Unix terminals |
| Async | `tokio` | Child processes, channels, timers |
| ACP client | `agent-client-protocol` 5.x with the `process` feature | Official Rust SDK |
| Codex client | Hand-written JSON-RPC client | Types come from `codex app-server generate-json-schema`, so they match the installed version |
| HTTP | `reqwest` with rustls | Used only for the Claude usage call |
| Storage | `rusqlite` with the bundled feature, TOML for config | Session and account index |
| Secrets | `keyring` | Stores Devin API keys in the OS credential store |
| Composer | `ratatui-textarea` | Multi-line input |
| Rendering | `pulldown-cmark`, `syntect`, `similar` | Markdown, code highlighting, diffs |
| Terminal drawer | `portable-pty`, `vt100`, `tui-term` | Real shells inside the drawer, including ConPTY on Windows |
| Clipboard | `arboard` | Text copy, and image paste into the composer |
| Git | `git` command line through `tokio::process` | Branch and worktree data without linking libgit2 |
| Fuzzy matching | `nucleo-matcher` | Command palette, slash menu, file mentions |
| Support | `clap`, `tracing` to a log file, `color-eyre`, `thiserror` | |
| Tests | `insta` with ratatui's `TestBackend`, plus a fake ACP agent binary | |

## Base skeleton

The base skeleton is the whole UI shell, built in Phase 1 against fake data. It has no agent connected. Every later phase replaces fake data with real data and does not change the shell's structure.

All of it is new Rust code written for this project. Copy no source code, text, icons, themes or product names from any other project. If a later change does bring in third-party code, keep that code's license notice, because its license requires it.

### Parts

| Part | Behavior |
| --- | --- |
| Sidebar | A tree of projects, each holding its sessions. A project is a directory. Each session row shows a status mark, a title, an account badge and its age. Projects expand and collapse. The newest project and the newest session sort first. Each project shows its 10 most recent sessions, with a "show more" row |
| Sidebar context menu | Opens on right click or a key. Session actions: rename, archive, delete, copy path. Project actions: new session, open in editor, remove |
| Header | Session title, project badge, account badge, git branch, and a sidebar toggle when the sidebar is collapsed |
| Transcript | User messages, assistant markdown, and work rows. A work row is one tool call, command, file edit or plan step, with an icon, a one-line summary and an expandable body. Consecutive work rows fold into a group. The view follows new output unless you have scrolled up, and sending a message scrolls to the bottom |
| Composer | Multi-line input. `Enter` sends and `Shift+Enter` adds a line. A message sent during a running turn joins a queue. Pasting an image attaches it. `@` opens a file mention menu |
| Composer footer | Controls for account, model, reasoning level, interaction mode and permission mode. Each control opens a picker |
| Slash menu | `/` at the start of the composer opens a filtered command list. It merges built-in commands with the commands the agent advertises |
| Command palette | Fuzzy search over projects, sessions, commands and settings |
| Terminal drawer | A drawer under the chat that holds real shells in the session's directory. It supports new, split and close |
| Usage panel | At the bottom of the sidebar. Described in the usage section |
| Settings screen | Accounts, provider binaries and their versions, theme, keybindings, defaults |
| Notices | One-line toasts for errors, completed background turns and available provider updates |
| Status marks | Idle, running, waiting for permission, failed, unread output |

### Responsive rules

One pure function takes the terminal width and the sidebar preference and returns what to show. Nothing else decides layout.

- The sidebar is 32 columns wide.
- If the chat would be narrower than 46 columns with the sidebar open, the sidebar collapses and cannot be opened.
- If the chat would be narrower than 58 columns, the header shows a sidebar toggle and the sidebar follows the saved preference.
- The composer footer drops control labels in a fixed order as the chat narrows: reasoning first, then model, then mode. Icons remain.
- The header's project badge appears only at 140 columns or more.

### Keybindings

Keybindings live in `keybindings.toml` in the config directory. Each rule has a key, a command id and an optional `when` expression.

```toml
[[bind]]
key = "ctrl+t"
command = "terminal.toggle"

[[bind]]
key = "ctrl+n"
command = "terminal.new"
when = "terminalFocus"

[[bind]]
key = "ctrl+n"
command = "session.new"
when = "!terminalFocus"
```

- `when` supports `!`, `&&`, `||` and parentheses over context keys: `terminalFocus`, `terminalOpen`, `composerFocus`, `sidebarFocus`, `turnRunning`. An unknown key is false.
- Rules are checked in file order after the defaults. The last rule whose key matches and whose `when` is true wins.
- An invalid rule is skipped and reported in a notice. The rest of the file still loads.
- Every UI action is a command id. Keys, the palette, the slash menu and context menus all dispatch the same commands.

### Themes

A theme is a TOML file of named color roles, such as `sidebar.bg`, `text.muted` and `status.running`. Widgets read roles and never hold literal colors. The skeleton ships one dark and one light theme, and falls back to the terminal's 16 colors when true color is unavailable.

### Engine boundary

The UI talks to an `engine` crate through two channels: commands in, events out. The engine owns accounts, provider processes, sessions and persistence. It runs inside the same process. The boundary carries only serializable values, so the engine can later move into a background process that keeps sessions running after the window closes, without changes to the UI.

### Skeleton modules

Each module is pure logic with unit tests, and `view` code only draws what they return.

```
tui/src/
  app.rs            AppState, Action, update
  layout.rs         the responsive function
  keymap.rs         rules, when-expressions, key parsing
  commands.rs       command ids and the registry
  theme.rs          color roles, theme loading
  sidebar/          tree model, selection, expansion, context menu, usage panel
  transcript/       message layout, work rows, markdown, scroll state
  composer/         input, submit rules, queue, slash menu, mentions, footer controls
  palette.rs        command palette
  terminal/         drawer, panes, pty sessions
  settings/         settings screens
  notices.rs        toasts
  clipboard.rs      text and image
  prefs.rs          saved UI state: sidebar, expanded projects, last session
```

## Accounts

An account is the unit that owns a login, a set of sessions and a usage reading. A provider is only the kind of agent. Every session and every usage row refers to an account, never to a provider directly. This is the rule that makes three accounts of one provider work the same way as one account each.

### Profile directories

Each account gets its own directory. Hyperlattice starts the agent process with an environment variable that points the agent at that directory, so two accounts of one provider never share credentials or session files.

```
<data dir>/hyperlattice/
  hyperlattice.db
  accounts/
    codex-work/        CODEX_HOME for this account
    codex-personal/
    claude-main/       CLAUDE_CONFIG_DIR for this account
    devin-team-a/
```

The data directory is `%APPDATA%` on Windows and `$XDG_DATA_HOME` or `~/.local/share` elsewhere.

An account can also be "adopted". An adopted account uses the provider's default location, such as `~/.codex` or `~/.claude`, so the logins you already have appear on first run without signing in again. Only one adopted account can exist per provider.

### Adding an account

1. Choose "Add account" in the account manager and pick a provider and a label.
2. Hyperlattice creates the profile directory.
3. Hyperlattice suspends its screen and runs the provider's own login command with the profile environment variable set: `codex login`, `claude auth login`, or `devin auth login`. The browser flow belongs to the provider. Hyperlattice never sees a password.
4. Hyperlattice reads the account identity, such as the email and plan, from the provider and stores it with the account.

### Devin accounts

Devin has no documented variable for moving its credentials file. Phase 0 tests these options in order:

1. Pass the account's API key to each `devin acp` process through `WINDSURF_API_KEY`, or through the ACP `authenticate` request. The key lives in the OS credential store. This is the preferred option.
2. Override `APPDATA` on Windows or `XDG_DATA_HOME` elsewhere for the child process. This is the fallback, because the agent's shell commands inherit the changed variable and other tools then read the wrong directory.

Two more facts to test:

- `devin acp` clients share a background daemon by default. Accounts may need `--process-model in-process` so that one daemon does not serve two accounts.
- With option 1, Devin session files for all accounts share one directory. Hyperlattice records the owning account in its own database and resumes a session only under that account.

### Processes

- Codex: one `codex app-server` process per account, started on first use. It serves all sessions and the usage reads for that account.
- Claude and Devin: one ACP process per account, started on first use, with one ACP session per chat.
- An account with no open session has no process. A usage refresh for an idle Codex account starts the app-server, reads the limits and stops it.

## Architecture

Two shapes were compared.

- ACP for all three providers. This needs one client, but Codex would need a third-party adapter and a separate path for usage and thread listing.
- One trait with two transports. ACP for Devin and Claude, app-server for Codex. This is the chosen shape. Codex gets chat, session listing and usage from one first-party process, and the UI does not see the difference.

### Workspace

```
crates/
  core/        domain types only, no IO
  accounts/    account registry, profile directories, login flows, secrets
  providers/   Provider trait, acp.rs for Devin and Claude, codex.rs
  usage/       UsageSource trait, one implementation per provider, cache and backoff
  store/       SQLite index, config
  engine/      owns the crates above, exposes commands in and events out
  tui/         the base skeleton and the binary, depends on core and engine only
```

### Core types

```rust
enum ProviderId { Codex, Claude, Devin }

struct AccountId(Uuid);

struct Account {
    id: AccountId,
    provider: ProviderId,
    label: String,                 // "work", "personal"
    identity: Option<Identity>,    // email and plan, read from the provider
    profile: Profile,
}

enum Profile {
    Adopted,                       // the provider's default location
    Isolated(PathBuf),             // a directory under accounts/
    ApiKey { secret_ref: String }, // Devin key in the OS credential store
}

struct SessionMeta {
    id: SessionId,
    account: AccountId,            // never a bare ProviderId
    project: ProjectId,
    title: String,
    cwd: PathBuf,                  // the project directory or one of its worktrees
    branch: Option<String>,
    updated_at: DateTime<Utc>,
}

struct Project { id: ProjectId, root: PathBuf, name: String }

enum AgentEvent {                  // every provider normalizes into this
    TextDelta(String),
    ThoughtDelta(String),
    ToolCall(ToolCall),
    ToolUpdate(ToolUpdate),
    Diff(FileDiff),
    Plan(Vec<PlanItem>),
    PermissionRequest { id: RequestId, options: Vec<PermissionOption> },
    TurnEnded(StopReason),
    Error(ProviderError),
}

// A Provider value is bound to one account when it is built.
trait Provider {
    async fn list_sessions(&self) -> Result<Vec<SessionMeta>>;
    async fn open(&self, target: SessionTarget) -> Result<SessionHandle>;
}

enum SessionTarget { New { cwd: PathBuf }, Resume(SessionId) }

// SessionHandle: prompt(), cancel(), respond_permission(), events: Receiver<AgentEvent>

struct UsageWindow {
    label: String,                 // "5h", "7d", "7d Opus", "daily"
    used_pct: f32,
    resets_at: Option<DateTime<Utc>>,
}

enum UsageState {
    Fresh(Vec<UsageWindow>),
    Stale { windows: Vec<UsageWindow>, as_of: DateTime<Utc> },
    Unavailable(String),
}

// The usage panel reads a map from AccountId to UsageState.
```

`Profile` has one function, `fn env(&self) -> Vec<(OsString, OsString)>`, that returns the variables for a child process. That function is the only place that knows `CODEX_HOME`, `CLAUDE_CONFIG_DIR` and the Devin variables.

### Event loop

The UI is a single loop. Terminal input, agent events and usage ticks all arrive on one channel as `Action` values. One `update` function changes `AppState` and one `view` function draws it. Each open session owns its transcript, so background sessions keep streaming while another session is on screen.

### Database

```
accounts(id, provider, label, profile_kind, profile_path, secret_ref, email, plan, created_at)
projects(id, root, name, created_at)
sessions(id, account_id, project_id, provider_session_id, title, cwd, branch, updated_at, archived)
usage_cache(account_id, payload_json, fetched_at, next_allowed_at, backoff_step)
```

`sessions.account_id` is a foreign key. Removing an account asks for confirmation and then archives its sessions. It deletes the profile directory only if you ask for that separately.

## Usage

| Provider | Source | Refresh |
| --- | --- | --- |
| Codex | `account/rateLimits/read` | Every 5 minutes, and after each turn |
| Claude | OAuth usage endpoint | Every 10 minutes at most |
| Devin | Unverified | Decided in Phase 0 |

Rules for the Claude source:

- Send `anthropic-beta: oauth-2025-04-20` and a Claude Code user agent. Without them the endpoint returns 429.
- Keep a 10-minute minimum between calls per account. Community tools report that polling every 30 to 120 seconds causes 429 responses for about half an hour.
- Save backoff to the `usage_cache` table so that a restart does not reset it. Steps are 5 minutes, 10 minutes, 20 minutes, then 1 hour.
- Never refresh the OAuth token. Read the access token from the account's credentials file each time. If it has expired, show the last reading as stale. Claude Code refreshes the token the next time that account runs, and a second refresher could invalidate the CLI's login.
- Stagger calls across accounts so that three Claude accounts do not call at the same moment.

A failed refresh never removes data. The panel keeps the last reading and shows its age.

## Feature parity

The target is that nothing you can do in the Codex CLI, in Claude Code, or in the base skeleton is lost by working in Hyperlattice.

### Why parity is reachable

Hyperlattice does not reimplement the agents. It starts the real ones. Everything that happens inside the agent works without any Hyperlattice code: built-in tools, skills, hooks, subagents, memory files such as `AGENTS.md` and `CLAUDE.md`, MCP servers, plugins, sandboxing and web search. Hyperlattice owes a UI only for the features that need the user: prompts, pickers, approvals and views.

### Three levels

Every agent feature is delivered at one of three levels. The parity checklist records the level for each feature.

1. **Native UI.** Hyperlattice has its own control or view for it.
2. **Pass-through.** The agent's slash command runs through the slash menu and its text or list output appears in the transcript.
3. **Native CLI handoff.** The command `session.openInNativeCli` opens the agent's own CLI in the terminal drawer, on the same session and under the same account profile, for example `codex resume <id>` or `claude --resume <id>`. Hyperlattice pauses its own view of that session until the CLI exits, then reloads the session. This level covers any full-screen interactive screen an agent has that Hyperlattice has no UI for, so no feature is unreachable.

### Capabilities

Each provider reports what it supports when it connects. The UI shows a control only when the capability is present, and never branches on the provider's name.

```rust
struct Capabilities {
    fork: bool, revert: bool, steer: bool, compact: bool, review: bool,
    goals: bool, images: bool, mentions: bool, subagents: bool,
    models: Vec<ModelInfo>, modes: Vec<ModeInfo>, efforts: Vec<String>,
    slash_commands: Vec<SlashCommand>,
    mcp_status: bool, in_app_login: bool, session_list: bool,
}
```

### Feature map

Codex methods come from the schema generated by the installed `codex app-server`. Claude features come from the ACP adapter's documented feature list. Devin supports what `devin acp` advertises at connection time, which Phase 0 records.

| Feature | Codex | Claude |
| --- | --- | --- |
| Streaming text, reasoning, plans, todo lists | `item/*` and `turn/plan/updated` notifications | ACP session updates |
| Command, file and permission approvals | `item/*/requestApproval` requests | ACP permission requests |
| Questions from the agent to the user | `item/tool/requestUserInput` | ACP elicitation |
| Cancel a turn | `turn/interrupt` | `session/cancel` |
| Steer a running turn | `turn/steer` | ACP steering |
| Queue messages | Hyperlattice queue | Hyperlattice queue |
| List, resume, rename, archive, delete sessions | `thread/list`, `thread/resume`, `thread/name/set`, `thread/archive`, `thread/delete` | `session/list`, `session/resume`, `session/set_title`, `session/delete` |
| Fork a session | `thread/fork` | `session/fork` |
| Revert to an earlier point | `thread/revert` | Unverified. Handoff until confirmed |
| Compact context | `thread/compact/start` | `/compact` |
| Code review | `review/start` | `/review` pass-through |
| Long-running goals | `thread/goal/*` | Adapter goal extension |
| Model, reasoning level, mode, permission profile | `model/list`, `permissionProfile/list`, thread settings | ACP config options |
| Images and file mentions | Thread attachments, fuzzy file search | ACP images and mentions |
| Subagent transcripts | Items in the thread | Nested subagent transcripts |
| Agent-run terminals | `item/commandExecution/*` | ACP terminals |
| Run a shell command yourself with `!` | `thread/shellCommand` | Terminal drawer, or pass-through if advertised |
| Slash commands, custom commands, skills | `skills/list` plus built-ins | Advertised over ACP |
| MCP status, sign-in, reconnect | `mcpServerStatus/list`, `mcpServer/oauth/login` | `/mcp` |
| Plugins | `plugin/*` | `/plugin` |
| Hooks | `hooks/list` to view. They run inside the agent | They run inside the agent |
| Sign in and sign out | `account/login/start`, `account/logout` | The CLI's login command |
| Token and context usage per session | `thread/tokenUsage/updated` | ACP usage updates, `/context` |
| Account limits | `account/rateLimits/read`, `account/usage/read` | OAuth usage endpoint |
| Config editing | `config/read`, `config/value/write` | Handoff |
| Anything else | Handoff | Handoff |

### Base skeleton features that need the engine

These complete the base skeleton once real agents are connected.

| Feature | Behavior |
| --- | --- |
| Turn diff panel | A side panel with the files changed in a turn or in the whole session, as unified diffs |
| Checkpoints | A checkpoint after every turn. Revert restores the files and the conversation to that turn. It uses the agent's own revert when the capability exists and a git-based snapshot otherwise |
| Worktrees | A new session runs in the project directory or in a new git worktree on its own branch, so parallel sessions do not edit the same files |
| Branch control | Show, switch and create branches from the header |
| Source control actions | Commit, push and open a pull request for the session's branch, with a generated message you can edit |
| Project scripts | Named commands per project, such as test and dev. Each has a command id of the form `script.<id>.run`, so it can have a key and appears in the palette. Output goes to the terminal drawer |
| Open in editor | Open the project, a worktree or a changed file in your editor |
| Plan mode | The agent proposes a plan. You accept it, edit it or reply, and accepting starts the build turn |
| Attachments | Images from the clipboard or a path, shown inline where the terminal supports images |
| Provider health | Each provider's binary, version, login state and available update |
| Session titles | Generated from the first message and editable |

## Layout

```
┌ Hyperlattice ─────────┬ fix-auth-bug · api · claude/main · main ──────┐
│ ▾ api                 │ you  add retry to the token refresh           │
│   ● fix-auth-bug   Cm │                                               │
│     refactor-db    Xw │ claude  I'll start by reading auth.rs...      │
│   ◌ perf-pass      Xp │   ▸ edit src/auth.rs  +12 -3                  │
│ ▾ hyperlattice        │   ? Run `cargo test`?  [y] once [a] always    │
│     tui-plan       Da │                                               │
│ ▸ website             ├───────────────────────────────────────────────┤
│                       │ > _                                           │
├ Usage ────────────────┤ claude/main · model · high · build · ask      │
│ Claude main  5h ██░ 62├ Terminal ─────────────────────────────────────┤
│              7d █░░ 21│ ~/code/api $ cargo test                       │
│ Codex work   5h ██░ 40│                                               │
│ Codex pers.  5h ░░░  3│                                               │
│ Devin team-a wk █░░ 35│                                               │
└───────────────────────┴───────────────────────────────────────────────┘
```

- The sidebar groups sessions by project. Each session carries an account badge, such as `Cm` for Claude "main" and `Xw` for Codex "work". An option regroups the sidebar by account.
- The usage panel lists accounts by how close they are to a limit and scrolls when there are many. The full usage screen shows every window, reset time and reading age for every account.
- A new session asks for an account, not a provider. The picker shows each account's remaining usage next to its label.
- The terminal drawer is closed by default.

### Default keys

These are the defaults. `keybindings.toml` can change any of them.

| Key | Command | Action |
| --- | --- | --- |
| `Ctrl+B` | `sidebar.toggle` | Toggle the sidebar |
| `Ctrl+N` | `session.new` | New session in the active project, with the account picker |
| `Ctrl+Shift+N` | `project.add` | Add a project directory |
| `Ctrl+Tab`, `Alt+1..9` | `session.next`, `session.select` | Switch session |
| `Ctrl+P` | `palette.open` | Command palette |
| `Ctrl+T` | `terminal.toggle` | Open or close the terminal drawer |
| `Ctrl+D` | `terminal.split` | Split the terminal, when the terminal has focus |
| `Ctrl+W` | `terminal.close` | Close the focused terminal |
| `Ctrl+O` | `project.openInEditor` | Open the project in your editor |
| `/status` | `usage.open` | Full usage screen |
| `/accounts` | `accounts.open` | Account manager |
| `Esc` | `turn.cancel`, `permission.reject` | Close a menu, decline a permission request, or cancel the running turn |
| `Alt+P` | `composer.model` | Open the model picker |
| `Shift+Tab` | `composer.permission` | Open the permission picker |
| `Ctrl+Q` | `app.quit` | Exit Hyperlattice |

The sidebar, pickers and context menus also take mouse input.

## Phases

Each phase ends in something you can run and check.

### Phase 0: protocol and isolation spikes

Throwaway scripts, with the real payloads saved as test fixtures.

- Drive `devin acp` through one prompt.
- Drive `codex app-server` through one turn and one `account/rateLimits/read`.
- Call the Claude usage endpoint once.
- Start two `codex app-server` processes with different `CODEX_HOME` values and confirm each reports its own account.
- Start two Claude adapters with different `CLAUDE_CONFIG_DIR` values and confirm the same.
- Test the Devin account options listed above, including the daemon question.
- Find a source for Devin account quota. Candidates are an ACP extension method, a slash command over ACP, and the HTTP call the CLI's `/usage` makes.

Done when: a short findings file records what worked for each item, and the Devin decisions are made.

### Phase 1: base skeleton

Build everything in the base skeleton section against a fake engine. The fake engine replays a scripted session, so streaming, work rows, permission prompts and failures are all visible without an agent. The fake data includes two accounts for one provider. Order of work:

1. Workspace, event loop, terminal restore on panic, the engine boundary and the fake engine.
2. Theme roles, the responsive function, and the sidebar, header and transcript with fixed content.
3. Commands, the keymap with `when` expressions, the command palette.
4. Composer, footer controls, pickers, slash menu, message queue.
5. Sidebar tree behavior, context menu, saved UI state.
6. Transcript work rows, markdown, code highlighting, diffs, scroll rules.
7. Terminal drawer with real shells.
8. Settings screens, notices, clipboard.

Done when: every part in the base skeleton table works against the fake engine, each pure module has unit tests, and snapshot tests cover the layout at 60, 100 and 160 columns.

### Phase 2: accounts

The `accounts` crate, the database tables, the account manager screen, adoption of existing logins, and the add-account login flow for one provider.

Done when: two accounts of one provider can be added and each shows its own identity after a restart.

### Phase 3: ACP provider with Devin

New session, streaming text, tool calls, permission prompts and cancel, bound to an account.

Done when: two Devin accounts each hold a live chat at the same time.

### Phase 4: Claude

The same ACP code with a different launch command and profile variable. On Windows the adapter is an npm `.cmd` shim, which needs explicit spawn handling.

### Phase 5: Codex

The app-server client, mapped to the same `AgentEvent`, one process per account.

### Phase 6: session persistence

The session index, resume through `session/load` and `thread/resume`, and import of existing sessions per account where the agent can list them.

Done when: sessions from every account reappear after a restart and resume under the right account.

### Phase 7: usage panel

The three usage sources, the cache and backoff, the sidebar bars and the full usage screen, all keyed by account.

Done when: every signed-in account shows a reading or a stated reason for having none.

### Phase 8: parity features

The features in the feature map that are not yet at their target level, then the base skeleton features that need the engine. Order: fork, revert and checkpoints; worktrees and branch control; turn diff panel; plan mode; steering; MCP, plugin and skills views; source control actions; project scripts; native CLI handoff.

Done when: the parity checklist has a level and a passing check for every row of the feature map, for every provider.

### Phase 9: parity audit and polish

List every slash command and flag of the installed Codex CLI and Claude Code, and assign each one a level. Any command with no level becomes a task. Repeat this audit when a provider releases a new version. Then more themes, and the background engine process if sessions should outlive the window.

## Risks

| Risk | Effect | Plan |
| --- | --- | --- |
| No confirmed source for Devin account quota | Devin rows show per-session stats only | Settle in Phase 0. The documented ACP commands include `/session-stats` and not `/usage` |
| Devin account isolation is unverified | Several Devin accounts may need API keys instead of browser logins | Settle in Phase 0 before Phase 2 |
| The Claude usage endpoint is undocumented | It can change or start refusing calls | Cache, backoff, stale display, fixture tests |
| `codex app-server` is marked experimental | Protocol changes between Codex versions | Generate types from the installed version and check the version at startup |
| The Claude ACP adapter is a separate program | One more thing to install and keep current | Its releases include standalone executables that need no Node. Hyperlattice finds one and checks its version |
| Agents add features faster than Hyperlattice adds UI | A new agent feature has no control | Pass-through and the native CLI handoff cover it until a native UI exists. Phase 9 repeats the audit |
| The native CLI and Hyperlattice both write one session | Diverged session state | Only one of them holds a session at a time. Hyperlattice releases the session before the handoff and reloads it after |
| Many accounts mean many child processes | Memory use grows | Start processes on first use and stop them when idle |
| Provider terms on multiple accounts | An account could be restricted | No automatic account switching. The user decides which account runs each session |
