# Hyperlattice implementation plan

Written December 21, 2026, after the pivot away from the TUI.

**Implementation status, December 21.** Checkboxes indicate code or documentation present. The exit criteria are separate. Phases 3 through 5 and 7 have implementations but have not had field trials. The Windows release CLI and the desktop app are separate builds. No installer has been produced for this revision. The hub needs a security review before use with sensitive repositories.

**The desktop app now runs T3 Code's own server**, not an imitation of it. Phase 2b describes this. Loops, the Edits panel and the inbox are not in the new interface yet.

The [peer guide](peers.md), [loop guide](loops.md) and [hub guide](hub.md) describe setup from the command line. A desktop terminal starts a local shell in the thread's folder and can reconnect to that shell. It cannot take over a running external terminal. Only labeled mux panes report blocked state. Search budgets are local to each daemon and loop. Release monitoring covers an allowlist of public npm and Cargo packages.

## 1. What we are building

> Pi Roam, T3 Code and Cursor are where agents work. Hyperlattice is how they avoid stepping on each other, across tools and machines.

Each person keeps their own agent environment. Hyperlattice runs a small daemon on every machine that finds agent threads, watches the folders they work in, and shares a live picture with the people and agents in a loop. A desktop app shows that picture.

The app uses T3 Code's own interface and server, copied into `ui/` and started by the daemon. People are at the top left, each with their devices. **The main area is the selected thread's chat.** You can read it as it happens, write to the agent, and join a teammate's chat live if they opened it. The diff, the edits as they happen, a preview and a terminal are optional panels on the right.

The rule everything else follows: **watch the files, not the apps.** A diff comes from the filesystem and Git, so it works for any tool, including tools that don't exist yet. Reading a tool's session logs adds detail (who, why, what next) but is never required to see a change.

### Not building

- Another agent loop or model router. Each person uses their own subscription or key. The chat reads a tool's own session log and hands messages to that tool.
- A code editor. The diff view is read-only.
- A sandbox or cloud execution service.
- A TUI.

## 2. The demo that defines success

Sam runs a Cursor agent on their laptop. Ana runs Codex on hers. You run a T3 Code thread on yours. All three are in one loop on one repository.

1. You open Hyperlattice and see three threads under three machines.
2. You click Sam's thread, which they opened to you. You read the chat as it happens and open the diff beside it. You write a message, and their agent gets it once Sam approves it.
3. Ana's agent starts editing `auth/session.rs`, which Sam's thread claimed. Ana's agent gets a warning before the write, and you see the same warning.
4. You scrub back ten minutes and see which thread wrote which lines.

Every phase below moves toward this. If a task doesn't, it waits.

## 3. Where we start

The purge kept four crates.

| Crate | What it has today | Role from here |
| --- | --- | --- |
| `hl-core` | IDs, agent event types, session types, ownership and handoff records, usage and account types | Shared vocabulary for daemon, app and hub |
| `hl-engine` | History readers (Claude, Codex, Devin, Cursor ACP), search index, SQLite context store, handoff packages, worktree creation, account usage | Thread discovery, loop storage, handoff |
| `hl-mux` | Persistent terminal server, TCP and SSH transports, event journal, agent state detection from screen output, automations | Terminal pane, remote transport, "is this agent busy or blocked" |
| `hyperlattice` (CLI) | `mux`, `machine`, `hosts`, `nodes`, `handoff`, `context` commands | Admin and debugging surface for the daemon |

### Gaps in what survived

- **Cursor means `cursor-agent`.** The reader covers `~/.cursor/acp-sessions`. Chats from the Cursor IDE are not read. Cursor IDE users still get live diffs, but no thread title, plan or read set.
- **Project identity is a local folder path.** Two clones on two machines look unrelated.
- **No loop, no MCP server, no hooks.** The old MCP server was tied to the removed orchestrator. It is in the `pre-purge` tag if parts are useful.

## 4. Architecture

```mermaid
flowchart LR
  subgraph You["Your machine"]
    T3["T3 Code"]
    CC["Claude Code"]
    FS[("worktrees and session logs")]
    D["hl-daemon"]
    App["Desktop app (Tauri)"]
    T3 --> FS
    CC --> FS
    FS --> D
    D <--> App
    CC <-. "hooks and MCP" .-> D
  end
  subgraph Sam["Sam's machine"]
    SD["hl-daemon"]
    SFS[("worktrees and session logs")]
    SFS --> SD
  end
  D <-- "Tailscale or SSH, later a hub" --> SD
```

### New code

| Path | Contents |
| --- | --- |
| `crates/daemon` | Discovery, watching, diffing, local API, peer sync, policy enforcement |
| `crates/loop` | Claims, overlap detection, digests, channel. Pure logic over the context store, no I/O of its own |
| `crates/mcp` | MCP server exposing the loop tools. A thin client of the daemon |
| `apps/desktop` | Tauri shell |
| `ui` | T3 Code's web app and server. Our parts are in `ui/apps/web/src/hyperlattice/` and `ui/apps/server/src/hyperlattice/` |
| `crates/hub` | Phase 7 only |

The daemon is separate from the mux server. A crash in diffing must not kill anyone's terminals.

### Decisions

| Question | Choice | Reason |
| --- | --- | --- |
| Desktop framework | Tauri | Keeps the Rust engine in-process or one socket away, and gives us web diff and terminal components |
| Diff component | CodeMirror merge for the Edits panel, plain hunks from the daemon for the Diff panel and the chat | It only renders visible lines and takes a custom gutter for attribution. Chosen without the Phase 0 spike, so large files are unproven |
| App to daemon | Local WebSocket with JSON messages, bound to loopback with a token file | Easy to debug, and embedded web views can use it |
| Interface to agents | T3 Code's server, one per machine, on loopback | Every feature works as in T3 Code, and newer versions can be merged in |
| Device to device, in the app | iroh, paired with a link that works once | Works across networks without Tailscale or an account. Traffic is encrypted between the devices. Public relays only help them find each other or pass on encrypted data |
| Someone without the app | T3 Code's guest page through a temporary Cloudflare tunnel, for one thread | They need only a browser |
| Daemon to daemon, for loops | Same protocol over Tailscale or an SSH tunnel | No server to run or secure until teams need one |
| Source of truth | The machine that owns the files | Peers cache. Nothing is uploaded to a third party |
| File watching | `notify` crate with debounce, plus a periodic `git status` sweep | Watchers drop events, especially on large trees |

## 5. Data model

| Type | Key fields | Notes |
| --- | --- | --- |
| `Machine` | id, name, owner, online | Extends the saved machines in `machine.rs` |
| `Repo` | id, remote URL (normalized), root commit | Lets two clones be recognized as one project |
| `Worktree` | id, repo, path, branch, merge base | The path never leaves the machine. Peers see repo-relative paths |
| `Thread` | id, tool, native id, worktree, title, state | Built from `history::Found` |
| `FileChange` | worktree, path, hunks, time, author | `author` is a thread, a human, or unknown |
| `Activity` | thread, path, kind (reading, writing, next) | Presence |
| `Claim` | thread, globs, expiry | Extends `OwnershipRecord` |
| `Digest` | thread, title, goal, files touched, plan, updated | Small by design |
| `Loop` | id, repo, brief, members, channel | Maps to a context scope |
| `Member` | person or agent, role | Viewer, Participant, Editor, Admin |

Every event carries a per-machine sequence number so a peer can reconnect and ask for "everything after N". Every action that changes state (claim, post, approve) carries a `requestId` so a retry counts once.

### Attribution

Who wrote a line is inferred, and the UI must say how sure it is.

1. A session log records an edit to that path near the time of the change: **certain**.
2. Only one thread is active in that worktree: **likely**.
3. Otherwise: **unknown**, shown as unknown.

Claude Code also logs which files a shell command changed. That counts as certain only if no other thread was active in the worktree. Other tools' shell edits fall into case 2 or 3.

## 6. Loops

A loop is a set of threads working on one repository.

- **Brief:** what the loop is for. Written by a person.
- **Claims:** file globs a thread intends to change. They warn; they don't lock.
- **Digests:** built without model calls from the title, latest user message, plan items and touched files. An agent may post a better summary itself.
- **Channel:** short messages between members.
- **Presence:** writing (from the watcher), reading (from session logs), next (from the plan).

### Warnings

| Condition | Severity |
| --- | --- |
| Two threads change overlapping lines of a file, compared against the merge base | High |
| Two threads change the same file | Medium |
| A thread writes inside another thread's claim | Medium |
| A thread changes a file another thread read recently | Low |

Low warnings appear in the UI only. They are not sent to agents, or agents will drown in them.

### Agent tools

| Tool | Returns |
| --- | --- |
| `loop_context(path?)` | Brief, claims and digests that matter for this file |
| `loop_claim(globs, note)` | Claim result and any conflicts |
| `loop_post(text, to?)` | Message id |
| `loop_search(query)` | Exa results, cached per loop and labeled with the thread that asked |

Responses are capped in size. The point is to replace re-reading each other's work, not to add to it.

### Delivery

Agents don't reliably call tools on their own, so warnings go through hooks where a tool has them (a pre-write check) and through MCP plus an `AGENTS.md` instruction where it doesn't. All five tools document a blocking pre-write hook; see [phase-0-notes.md](phase-0-notes.md).

Messages from other people's agents wait for your approval by default. A per-loop trust switch turns that off.

## 7. Security and privacy

This product shows one person's files to another. Get this wrong and nothing else matters.

The app and the command line share in different ways, with different limits.

### Links in the app

- Nothing listens for other devices until an invitation is made or accepted. An invitation works once, for 24 hours.
- A link for "My own device" gives full control in both directions. The app warns about this before it accepts one.
- Someone else sees only the projects that the owner chose. In each, they see threads made since they joined, or since the project was shared if that was later, unless the owner shows older ones. The owner can hide single threads, and a thread that came out of a hidden one is hidden too. A hidden thread stays hidden when its project is shared again. Chats are **not** redacted, and the app says so where projects are shared.
- A credential never leaves the device that signed in. The owner chooses, for each person, which of the owner's agents that person may run on the owner's subscriptions. The choice is made in the invitation and can change at any time. Nobody gets an agent by default, and someone without one can watch, read diffs and share a live cursor, but cannot start, change, cancel or stop anything.
- With an agent, they can start threads there, write in shared ones and stop runs without asking. Those agents are held to "auto-accept edits" and must be Claude Code or Codex. Only the owner can answer approvals or raise the access. A guest cannot write in a thread that has more access. A guest also cannot start messages that wait for an agent they may not run, or change a waiting message that someone else wrote. The owner can cancel a guest's waiting message, but not reword it.
- A message names the guest who wrote it. The owner's server adds the name and ignores what the guest's app claims. Messages from before this have no name.
- Claude Code asks the owner before most commands. Codex runs commands in its own sandbox, which can write only in the project. **Either agent may read other files on the machine**, so a guest must be someone the owner trusts. The invitation says so.
- Agents in threads that a guest has used cannot use the app's own tools, because those reach every project.
- When the owner takes an agent back, the guest's connection starts again without it and within a few seconds their waiting messages are cancelled and their running turns are stopped. The same happens when the owner takes a project back, pauses sharing or unlinks them. Files that a turn already changed stay changed, and resuming does not bring cancelled messages back. **Known gap:** a turn that the server continues by itself, after a restart or a usage limit, no longer counts as the guest's, so it is not stopped.
- The daemon writes these choices to `shared-ai.json`, by link. If the server cannot read that file, guests may run nothing. A thread that a guest wrote in is also named by an agent that the guest may run, not by the owner's usual one.
- The owner's server enforces all of this, in `ui/apps/server/src/hyperlattice/guest.ts`. It refuses every request it does not name. Pause cuts off everyone but the owner's own devices, and unlinking ends the link on both sides.
- "Share with guest" shares one thread through a public address while its link is open. Only the guest page can be reached there. Each message waits for the owner.

### Messages between people

- Linked people can write to each other, with threads and Markdown. The daemons send messages over the link, so no server keeps them. Each device has its own copy in `talks.db`.
- A message waits in an outbox until one of the other person's devices is online. One person's devices also copy sent, received and read messages to each other.
- A friend can only add messages to their own conversation. They cannot change a message, or mark one as read or delivered. Messages are untrusted input and never go to an agent.
- Pause also holds back other people's messages. They arrive after you resume. Unlinking keeps the conversation, and you can delete it on your own device.
- A person is known by the ID that their device reports. The first device to report an ID keeps it. Another device that claims the same ID shows up as a separate person, so it gets none of what the first one was given, and no messages meant for it. This also applies to a friend's own second computer, so share with each. A name proves nothing: anyone can type any name.

### Group chats with bots

- Hyperlattice runs no bot. You connect one that you already have, such as a Grok Bot, by the address and key of its webhook. A chat holds only you and your bots, never linked people. It is kept in `rooms.db`, which also holds the keys, unencrypted. The app never gets a saved key back.
- A bot is called with the message, up to 20 messages before it, and an address for its answer. That goes to whoever runs the bot, and the dialog where you connect one says what it sees. The key is never sent to another site than the one it was entered for.
- The answer comes back through the same temporary Cloudflare tunnel as "Share with guest", which stays open for 24 hours after the last call. A bot on this computer needs no tunnel. The address has a secret token that names one bot in one chat and can only add a message there. It ends when the bot leaves the chat.
- Bots write unasked only if you turn on check-ins, which ask them every 1 to 24 hours whether they have news. This is off by default.
- With several bots in a chat, only mentioned ones are called. Bots can call each other by mention, 6 times in a row at most until you write again.
- What a bot writes is untrusted. It is never sent to an agent in a thread.
- **Known gaps:** the tunnel gets a new address after a restart, so an answer to the old one is lost. Grok has no documented way to read a bot's reply, so the bot has to send it, as its instructions say.

### Services for agents

- Settings → Tools lists well-known MCP servers, such as Linear, to add in one click. Every agent on that machine gets them. The list has only addresses from the service's own documentation, and only services that the app can sign in to without registering first.
- Signing in inside the app needs the MCP gateway, which is off by default, in Labs.

### Other apps in the window

- An app such as Claude, Cursor, Orca, T3 Code or any web address opens as a page of its own in the window. It has its own cookies in `apps/<id>` in the data folder, and may use none of Hyperlattice's commands: the permissions in `apps/desktop/src-tauri/capabilities` name the interface's page only.
- An app cannot open Hyperlattice's own address. The header shows whose page is on screen, because an app can lead to another site that asks for a password.
- Orca runs on loopback only, started by the daemon, and ends when you quit it, remove it or stop the daemon. T3 Code must already be open. Both are asked for a sign-in through their own programs. That address is never shown or logged. Orca's is kept in a file that only you can read, so that a daemon that crashed finds its Orca again.
- Hyperlattice does not lead to T3 Code's makers. It offers T3 Code only where it is installed.
- Removing an app deletes what its page kept on this computer. **Known gap:** on macOS that only works while its page is open.
- An app's page is always above the interface. It is hidden while a menu or a dialog lies over it, and keeps running. Notices do not hide it, so an app can cover one. While an app has the keyboard, Hyperlattice's shortcuts do not work.
- On Linux, apps open in the browser.

### Sharing from the command line

- Sharing is **off** until turned on, per worktree. Levels: Off, Loop, Org. A visible Pause button stops everything.
- A built-in deny list (`.env*`, `*.pem`, `*.key`, `secrets/`, SSH and cloud credential files) applies before anything leaves the machine. Users can add entries, not remove built-ins. Git-ignored files are never shared.
- Scan outgoing hunks for token-shaped strings and redact them. This reduces leaks but will not catch all of them; say so in the UI.
- Session transcripts are not shared by default. Digests are, and the owner can read exactly what is sent.
- An owner can open one thread's chat to the people who can already see its worktree. They get messages, thoughts, commands and the names of shared files. Tool output, file contents and hidden file names are left out, and token-shaped strings are redacted.
- What a guest writes in an open chat waits on the owner's machine. It reaches the agent only after the owner approves it, with the guest's name on it.
- Policy is enforced by the daemon that owns the files, never by a peer or hub.
- No remote command execution and no remote file writes. The only things another person can send are a message for an agent and a request to start a thread. Both wait for the owner of the machine.
- A thread that someone else asked for runs on the owner's machine with the owner's account. It only starts in a shared worktree, never gets more than the right to edit that project, and its chat is open to everyone who can see the worktree. The owner sees the full text before allowing it.
- An owner can turn off the asking for one machine. Its people can then start threads and write in open chats there at once, so an agent acts on their words without anyone looking first. This is off by default, is set per machine, and ends with the pairing.
- Digests and messages from peers are untrusted input to an agent. Deliver them as labeled data, never as instructions.

## 8. Phases

Sizes are relative: S, M, L. Each phase ends with a test you can watch.

### Phase 0: spikes and cleanup (S)

Cheap answers to questions that could change the plan.

- [x] Get the test suite green on Windows, or mark platform-specific tests with `cfg(unix)` and a reason.
- [ ] Run CI on macOS and Linux again before supporting them. Since December 22 it runs on Windows only.
- [ ] Spike: T3 Code inside a Tauri web view. Partly answered: it refuses to be framed, so it needs a native child web view. Auth and keyboard shortcuts are open.
- [ ] Spike: watch a large repository on Windows during an agent run. Measure dropped events and CPU.
- [ ] Spike: diff component with a 10,000-line file updating once a second.
- [x] List hook support per tool: Claude Code, Codex, Cursor, Devin, Pi.
- [x] Pi: confirm the license of `earendil-works/pi`, its RPC or SDK mode, its session format, and whether Pi Roam accepts plugins.
- [ ] Talk to five people who run more than one agent. Ask what broke last week. This can cancel later phases.

**Exit:** a one-page note with each answer, and the plan updated to match. The answers so far are in [phase-0-notes.md](phase-0-notes.md).

### Phase 1: daemon (L)

Find threads, map them to folders, watch, stream diffs.

- [x] `crates/daemon` with a single-instance lock, config, logs.
- [x] Discovery: run `history::scan_cached` on an interval and on session log changes.
- [x] Structured paths and times for each tool call. Built as a separate incremental reader, `history::activity`, because attribution needs start and end times, and changing `ToolCall` would have invalidated every cached history.
- [x] Repo identity from the normalized remote URL and root commit.
- [x] Worktree watcher with debounce, ignore rules, deny list and `git status` sweep.
- [x] Diff engine: hunks against `HEAD` and against the thread's starting snapshot.
- [x] Append-only event log with sequence numbers and size limits.
- [x] Local API: list machines, threads and changes; subscribe from a sequence number.
- [x] CLI: `hyperlattice daemon start|status|stop`, `hyperlattice threads`, `hyperlattice watch <thread>`.

**Exit:** run Claude Code and Codex in two folders. `hyperlattice watch` prints each diff within one second, correctly attributed. Restart the daemon and nothing is lost or duplicated.

**Exit status:** not run with real agents. Scripted Claude Code and Codex sessions cover the same steps in `crates/daemon/tests`. On 2026-12-21 Roy chose to go on to Phase 2 without it.

### Phase 2: desktop app, own machine (M)

- [x] Tauri shell that starts or attaches to the daemon.
- [x] Left sidebar: machines, each opening to its threads, with state.
- [x] The thread's chat as the main area: messages, thoughts, grouped tool calls, plans.
- [x] Composer. T3 Code threads get messages through `t3 thread send`, which queues them. Claude Code and Codex continue their session once, without a window. Cursor, Devin and Pi threads are read-only.
- [x] Optional panels beside the chat: Diff and Edits. Preview and Terminal come in Phase 4.
- [x] Edits panel: follow mode (jump to the latest edit), replay scrubber, attribution gutter.
- [x] Settings at bottom left: per-worktree sharing, deny list, pause. Sharing levels are saved but do nothing until Phase 3.
- [x] Installer for Windows and macOS, unsigned.

**Exit:** use it daily for a week in place of opening an editor to check what an agent did. Write down every time you opened the editor anyway, and why.

### Phase 2b: T3 Code's interface and server (M)

- [x] Copy the web app, the server and their packages, with our name and icons.
- [x] The daemon starts the server, keeps it running and ends it with everything it started.
- [x] People at the top of the sidebar. Choosing a person shows their devices, and choosing a device starts a thread on it.
- [x] Permanent links between devices, for someone else or for your own computers.
- [x] Browser links to one thread for people without the app.
- [x] Messages between linked people, with threads and notifications.
- [x] Other apps in the window, with a section in the sidebar.
- [x] Group chats with your own bots, and a list of MCP services to add.
- [ ] Try a real Grok Bot through the real tunnel, and sign in to each listed service. Only tested with a stand-in bot on one computer.
- [ ] Try real Orca and T3 Code in the window. The interface is only tested in a browser with a stand-in for the window.
- [ ] Try links between two computers on different networks, and a browser link through the real Cloudflare. Only tested on one computer, with a stand-in for Cloudflare and a fake agent.
- [ ] An installer that includes the server and Node.
- [ ] Bring back what the previous interface had: the Edits panel, loops and the inbox.
- [ ] T3 Code features that need its own desktop shell: the built-in browser preview and connecting over SSH from the app.
- [ ] Delete `apps/desktop/src`.

### Phase 3: second machine (M)

This is the first version that does something an editor can't.

- [x] Peer connection over Tailscale with saved machine lookup and an SSH tunnel fallback.
- [x] Pairing: one-time code, per-peer token, revocable.
- [x] Enforce sharing levels and deny list on the sending side.
- [x] Reconnect and catch up by sequence number.
- [x] Show offline machines with the time of their last update.
- [x] Live join: an owner opens a chat, others read it as it happens, everyone sees who is there, and guests' messages wait for approval. Not tried between two machines.
- [ ] Adversarial tests: a peer requests denied paths, `../` paths, symlinks out of the worktree, and unshared worktrees. Unit tests of the sharing filter are written but have not been run. A test with two connected daemons is still missing.

**Exit:** the demo in section 2, steps 1 and 2, on two real machines on different networks.

### Phase 4: embeds and terminals (M)

| Kind | Tools | Treatment |
| --- | --- | --- |
| Web app | T3 Code, code-server | Web view in the Preview panel |
| Terminal agent | Claude Code, Codex CLI, Grok Build, Pi | Terminal panel backed by `hl-mux` |
| Native app | Cursor, VS Code, Ghostty | "Open in" button. Diff and Live still work |

- [x] Preview panel for web apps, with a configurable URL per thread.
- [x] Terminal panel with xterm.js speaking to the mux server.
- [x] Use `detect.rs` to show working, blocked and idle in the sidebar.
- [x] Embedding another person's environment is out of scope. You see their diffs, not their app.

**Exit:** start, watch and answer a Claude Code thread without leaving Hyperlattice.

### Phase 5: loops (L)

- [x] `crates/loop` implements claims, overlap detection, digests and the channel. Replicated operations live in the daemon's SQLite event log so observation and replay use the same sequence numbers.
- [x] Loop sync between daemons. Claims conflict rule: both stand and both are warned.
- [x] `crates/mcp` with the four tools in section 6.
- [x] Hooks for tools that support them, installed only with consent and removable with one command.
- [x] Approval queue for inbound messages; first answer wins.
- [x] `loop_search` with Exa, a local key and a per-loop cache and budget on each daemon.
- [x] Dependency changelog monitors through Exa, off by default.
- [x] Fork a teammate's thread into your own tool using the handoff package.
- [x] `@` mentions in the channel.

**Exit:** demo step 3. An agent gets a warning before writing into a claimed file and changes course without a person stepping in.

### Phase 6: benchmark (M)

Prove that loops help before building more of them. Details in section 10.

- [x] [Three-arm harness](../benchmarks/README.md), two paired feature tasks, merge scoring, measurements and a report generator.
- [ ] Connect the chosen agent environment through a usage-reporting adapter, collect runs and publish reviewed results.

**Exit:** a published result, including the case where loops don't help.

### Phase 7: teams (L, only if earlier phases earn it)

- [x] `crates/hub`: relay and presence, end-to-end encrypted so the hub can't read diffs.
- [x] Accounts, orgs and roles that carry down from org to loop to thread.
- [x] Agents get roles too: Editor on their own claims, Participant elsewhere.
- [x] A link for every thread, change and warning.
- [x] Optional Pi extension as a first-class agent, depending on Phase 0.

## 9. Testing

| Layer | How |
| --- | --- |
| Overlap detection, claims, redaction | Pure unit tests and property tests |
| History readers | Recorded fixtures per tool and version |
| Watcher and diff | Real Git repositories in temp folders, including renames, binary files, rebases and branch switches |
| Sync | Two daemons in one test with injected disconnects, duplicates and reordering |
| Security | The adversarial cases in Phase 3, run on every change |
| End to end | Scripted fake agents that edit files on a schedule |

After the purge, 109 tests failed on Windows. The causes were CRLF line endings in handoff tests, tests that spawn Unix programs, and one test that read the machine's real Tailscale network. They now pass, except for 22 that need a Unix shell or signals and are ignored on Windows with a reason.

On December 21, 2026 every Rust test passed on Windows for the first time since the rebuild. The app was tried by hand and by script on one Windows computer, with a stand-in for Claude Code: sharing, guest limits, approvals, browser guests, thread groups, links and terminals.

Not tried yet: turns with the real Claude Code and Codex, two separate computers or networks, a real Cloudflare address, macOS, Linux, CI for the new interface, large repositories and the benchmark.

### Before a release

1. An installer that includes Node and `ui/apps/server/dist` with its packages. Today's installer has only the shell, and the release workflow does not build the interface.
2. Use by its owner for some days, on two computers, with real agents.
3. A decision about the look. T3 Tools allows forks with their own name and logo that say they are unofficial, which this app does. `ui/TRADEMARK.md` also claims the "visual trade dress", and the app still looks like T3 Code. Ask them, or change the look.
4. Signed installers, and a way to update.
5. A repository description and home page that describe this app instead of the old terminal hub.

## 10. The benchmark

Research on cooperating agents (CooperBench) reported that agents did about 30% worse working together than one agent doing both tasks. So the claim "loops help" has to be measured.

- **Tasks:** pairs of features in the same repository that touch shared code.
- **Arms:** (a) two agents, no loop; (b) two agents with loop; (c) one agent doing both.
- **Measures:** tasks passing their tests after merge, merge conflicts, wall time, total tokens including loop and search tokens, warnings raised and how many mattered.
- **Controls:** same model, same prompts, several runs per pair.

Loops need to beat (a) clearly. If they don't, ship Hyperlattice as a viewer and drop the agent-facing tools.

## 11. Risks

| Risk | What we do | Stop or change course if |
| --- | --- | --- |
| Editors and agent apps add this | Stay cross-tool and cross-machine | Pi Roam or Cursor shows other tools' work side by side |
| Nobody wants to watch agents live | Interview in Phase 0, use it daily in Phase 2 | After a week you still open the editor instead |
| Tools change their session formats | Diffs don't depend on them; fixtures catch breakage | Keeping readers working takes most of the week |
| Warnings are noisy | Severity levels, low ones never reach agents | Users mute warnings |
| A secret leaks to a peer | Off by default, deny list, sender-side enforcement | Any leak pauses feature work |
| Embeds break | They are optional; Diff and Live never depend on them | Upkeep outweighs use |
| Scope | One demo, phases in order | A later phase starts before the earlier exit test passes |

## 12. Open questions

1. Who is the first user: a hackathon team or a small company? Hackathons make Phase 3 urgent and Phase 7 irrelevant.
2. Is the daemon open source and the hub paid?
3. Does the name stay?
4. Which tools are in the first demo? The plan assumes T3 Code, Codex and Cursor. Cursor IDE chat reading is extra work (see section 3).

## 13. First tasks

1. Commit the purge on `pivot/loops`.
2. Fix or gate the Windows test failures.
3. Run the T3 Code embed spike and the watcher spike.
4. Add `paths` to tool calls in the Claude reader.
5. Stand up `crates/daemon` with discovery and `hyperlattice threads`.
