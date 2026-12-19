# Mux agents

Port of the Herdr "agent" command surface into `hl-mux`. An agent is a pane
plus an optional server-side name. Everything is addressed by a target: a live
agent name, or a pane ID (anything the mux already accepts as a pane target).

## Commands

All commands are under `hyperlattice mux agent`. They print JSON (one
`AgentInfo` object, or an array for `list`), except `read` and `skill`, which
print text, and `explain`, `manifests`, `reload-manifests`, which print text
unless `--json` is given.

| Command | Example |
| --- | --- |
| `start <name> --kind <kind> --pane <pane> [--timeout MS] [--report-to PANE \| --no-report] [-- args...]` | `hyperlattice mux agent start worker --kind claude --pane 3fa9c1 -- --model opus` |
| `list` (alias `ls`) | `hyperlattice mux agent list` |
| `get <target>` | `hyperlattice mux agent get worker` |
| `rename <target> <name>` | `hyperlattice mux agent rename 3fa9c1 reviewer` |
| `rename <target> --clear` | `hyperlattice mux agent rename reviewer --clear` |
| `focus <target>` | `hyperlattice mux agent focus worker` |
| `prompt <target> <text> [--wait] [--until STATUS]... [--timeout MS]` | `hyperlattice mux agent prompt worker "run the tests" --wait --until done --timeout 600000` |
| `send-keys <target> <key>...` | `hyperlattice mux agent send-keys worker esc ctrl+c enter` |
| `read <target> [--source visible\|recent\|recent-unwrapped\|detection] [--lines N] [--format text\|ansi]` | `hyperlattice mux agent read worker --source recent-unwrapped --lines 120` |
| `wait <target> [--until STATUS]... [--timeout MS]` | `hyperlattice mux agent wait worker --until idle --until blocked` |
| `explain <target> [--json] [--verbose]` | `hyperlattice mux agent explain worker --verbose` |
| `explain --file PATH --agent LABEL [--json] [--verbose]` | `hyperlattice mux agent explain --file screen.txt --agent claude` |
| `manifests [--json]` | `hyperlattice mux agent manifests` |
| `reload-manifests [--json]` | `hyperlattice mux agent reload-manifests` |
| `skill [--install DIR [--force]]` | `hyperlattice mux agent skill --install ~/.claude/skills` |

Behavior:

- `start` types `<executable> <args>` plus Enter into an existing running
  pane, registers the name on it, and returns when the agent is ready. Timeout
  default 30000 ms, allowed 3001..=300000. Ready means: the pane produced
  output after the command and its state is idle or done, where the state is
  reported (OSC 7501) or detected from the screen. A blocked state, reported
  or detected, returns `agent_not_ready`; the name stays registered in that
  case and on `timeout`. If the state is neither reported nor detected, ready
  means 2 s without output (checked every 250 ms). Names match
  `[a-z][a-z0-9_-]{0,31}` and are unique among live agents; one name per pane.
- `start` checks the pane before typing anything:
  - `agent_pane_busy` if the pane is not running, already has a named agent,
    has any program status record (reported by OSC 7501 or detected from the
    screen), or is identified as an agent by its command or title.
  - The pane must have printed nothing for 300 ms. `start` waits up to 3 s for
    that and then fails with `agent_pane_busy`. This quiet check is the only
    test that a shell prompt is waiting; the mux does not know which process
    owns the pane foreground.
- `start` detects a failed launch: while waiting for readiness, if the last
  lines after the typed command contain the executable name together with
  `is not recognized as`, `command not found`, `No such file or directory`, or
  `: not found`, it fails with `agent_not_ready`, quotes that line, and removes
  the name.
- A successful `start` returns state `idle`: the startup is marked seen.
- Kinds (kind -> executable) are the `AGENT_KINDS` table in `agents.rs`: pi,
  claude, codex, gemini, cursor (`cursor-agent`), devin, opencode, copilot, amp,
  grok, droid, kiro (`kiro-cli`), qwen, cline, hermes, kilo.
- `rename` names any running pane (no kind, no reports). `--clear` removes
  only the name. A pane started with a report target keeps its kind and report
  target, stays in `list` without a name, and keeps reporting with `from=""`;
  naming it again keeps the target. A pane without a report target is removed
  from the registry.
- `focus` focuses the pane with the same code as `hyperlattice mux focus`
  (switches the active window of the pane's session and the focused pane) and
  marks the pane seen.
- `prompt` writes the text (bracketed paste when the pane has mode 2004 on,
  plain otherwise), waits 100 ms, then writes Enter. Submissions are serialized
  server-side. A blocked agent gets nothing and the call fails with
  `agent_blocked`. `--until` needs `--wait`. With `--wait`, unless the agent was
  already working, a working or blocked state must be seen within 5 s
  (`agent_prompt_stalled`); then the call waits for the first state in `--until`
  (default idle, done, blocked). No `--timeout` means wait forever.
- `send-keys` validates every key before writing. Keys: single characters,
  `enter`, `tab`, `esc`, `backspace`, `space`, arrows, `home`, `end`, `delete`,
  `insert`, `pageup`, `pagedown`, `shift+tab`, `ctrl+<a-z>`, `ctrl+space`.
- `wait` returns at once if the current state matches, otherwise it waits
  server-side on the event stream. Default states and timeout as for `prompt`.
  `--until idle` matches only `idle`; a finished agent that nobody has looked
  at is `done`, so use the default or `--until done` to wait for completion.
- A name is dropped when its pane exits or closes.
- `explain <target>` classifies the pane's current screen with the server's
  manifests and prints the effective state, where it came from (`reported`,
  `screen`, `output_timing`), the identified agent, the state the server is
  holding, and the matched rule. `explain --file` classifies a saved screen
  locally with the builtin manifests plus `<root>/agent-detection/`; it does
  not contact or start a server.
- `manifests` lists the loaded detection manifests (agent, version, rule
  count, `builtin` or the override file path, shadowed builtin version,
  `unverified`) and load warnings. `reload-manifests` re-reads the override
  directory, re-identifies and re-classifies every pane, and prints the same
  report.

States: `idle`, `working`, `done`, `blocked`, `error`, `unknown`. They come from
`agents::agent_state(&PaneInfo)`, which maps `PaneInfo.activity`: Idle -> idle,
Running/Working -> working, WaitingForApproval/WaitingForInput -> blocked,
Done -> done, Error -> error, anything else or a non-running pane -> unknown.
`blocked_kind` is `permission`, `question`, or `auth`.

`PaneInfo.activity` has three sources, in this order:

1. OSC 7501 program status records. If the pane has any, they decide and
   screen detection is suspended for that pane.
2. Screen detection (see `agent-detection.md`), for a running pane identified
   as an agent: working -> Working, blocked with kind permission ->
   WaitingForApproval, blocked otherwise -> WaitingForInput, idle -> Idle.
3. Output timing: Running until the server idle timeout (default 30 s) passes
   without output, then Idle. Used when detection has no result.

The done/seen rule below is applied to the result of these sources.

Detected changes emit the same `pane_activity_changed` events as reported
ones, so `wait`, `prompt --wait`, and reports behave the same for both.

Error messages start with a stable code followed by `: `:
`agent_not_found`, `agent_name_taken`, `agent_name_invalid`,
`agent_kind_unknown`, `agent_key_invalid`, `agent_pane_busy`, `agent_not_ready`,
`agent_blocked`, `agent_prompt_stalled`, `agent_exited`, `timeout`,
`invalid_request`, `pane_not_found` (pane helpers only).

## Done and seen

`done` means the agent finished and nobody has looked yet; `idle` means
finished and seen. The server keeps this per pane (`agents::Completion` in
`PaneCore`), so `agent get/list/wait`, `PaneInfo.activity`, and
`PaneActivityInfo.activity` agree.

- A pane becomes `done` (`PaneActivity::Done`) when its source state goes from
  working or blocked to idle. Source state `Running` (output timing) counts as
  working only for a pane with a registered name; an unnamed shell that stops
  printing stays `idle`.
- An OSC-reported `done` is `done` until seen, then `idle`. An OSC-reported
  `idle` after working or blocked is `done` until seen.
- The pane is marked seen by `hyperlattice mux focus` (the `Focus` request;
  the pane that ends up focused in the active window of that session), by
  `agent focus`, and once when `agent start` returns ready. Seen turns `done`
  into `idle` and emits `pane_activity_changed`.
- When the agent works again (working, blocked, or for named panes new output
  after idle) the mark is cleared, and the next completion is `done` again.
- Reads (`agent read`, `capture`), `get`, `list`, and `wait` do not mark seen.
  Attaching a client does not mark seen. An attached client marks a pane seen
  only where it sends the `Focus` request (`attach.rs` does for its focus
  action).
- The flag is in memory only. After a server restart every pane starts
  without a pending completion.
- Because detected and timing-based completions are now `done`, started
  agents send the `done` report for them too (before, only OSC `done` did).

## Read sources

`agent read` is answered by the server (`AgentRequest::Read`).

| Source | Content | `--lines` absent | `--lines N` |
| --- | --- | --- | --- |
| `recent` (default) | scrollback and screen, one line per terminal row | last 80 lines | last N lines |
| `recent-unwrapped` | same, soft-wrapped rows joined | last 80 lines | last N lines |
| `visible` | the current screen | whole screen | last N lines |
| `detection` | the snapshot the classifier sees (`detect::snapshot_from_screen`, the bottom rows of the screen) | whole snapshot | last N lines |

Trailing blank rows are dropped before lines are counted, so `--lines 5` is
the last five rows that have text above the cursor, not five blank rows below
it. `--format ansi` returns the same rows with SGR sequences from
`render::capture_vt_limited`; rows are never unwrapped in that format, and
`detection` is always plain text. Output ends with one newline.

## Pane helpers

Under `hyperlattice mux pane`, for panes that are not agents. They take a pane
target (not an agent name) and print `{"pane": "..."}`; `wait-output` adds
`"line"`.

| Command | Example |
| --- | --- |
| `pane send-text <pane> <text>` | `hyperlattice mux pane send-text 3fa9c1 "y"` |
| `pane run <pane> <command>` | `hyperlattice mux pane run 3fa9c1 "cargo test"` |
| `pane wait-output <pane> --match <text> [--lines N] [--timeout MS]` | `hyperlattice mux pane wait-output 3fa9c1 --match "test result:" --timeout 300000` |

- `send-text` writes the text as is, without Enter. It is the same input as
  `hyperlattice mux send --block <pane> <text>`, with the pane resolved across
  sessions.
- `run` submits the command like `agent prompt` does: bracketed paste when the
  pane has it on, then Enter after 100 ms, serialized with other submissions.
  `hyperlattice mux run` is a different command: it creates a new pane.
- `wait-output` searches the unwrapped recent output (last 80 lines, or
  `--lines`) for a line that contains the text. It checks the existing output
  first and returns the last matching line. Otherwise it sleeps until a pane
  on the server prints output and checks again (at most every 25 ms, and once
  a second to notice that the pane ended). Errors: `timeout`, `agent_exited`
  when the pane ends, `pane_not_found`, `invalid_request` for an empty text.
  Without `--timeout` it waits forever. There is no `--regex`: the crate has
  no regex dependency.
- Already present and not duplicated: `mux send`, `mux send-key`,
  `mux wait-event`, `mux capture`.

## Skill file

`crates/mux/skill/SKILL.md` (front matter `name: hyperlattice-mux`) teaches a
coding agent to split a pane, start and prompt a helper, wait, read, answer a
blocked agent, handle `<hl-agent .../>` reports, use `--machine`, and read the
error codes. It is embedded in the binary.

- `hyperlattice mux agent skill` prints it.
- `hyperlattice mux agent skill --install DIR` writes
  `DIR/hyperlattice-mux/SKILL.md`, creating directories, and prints the path.
  An identical file is left alone; a different file is an error unless
  `--force` is given.
- The command is local: it does not contact or start a mux server.
- A unit test parses every `hyperlattice mux ...` and
  `hyperlattice --machine <label> mux ...` line in the file's fenced blocks
  with the real clap definitions, and checks that every error code and agent
  kind is listed.

## Reports

`start` records a report pane: `--report-to`, else `$HL_MUX_PANE` (set by the
mux inside every pane) when that pane exists on the server. `--no-report`
starts without one even when `$HL_MUX_PANE` is set. When the started
agent becomes done or blocked, or its pane exits or closes, the server submits
one line to the report pane's input (same paste/Enter path as `prompt`):

```
<hl-agent from="worker" pane="pane:1b9d...-full-id" state="done"/>
<hl-agent from="worker" pane="pane:..." state="blocked" kind="permission"/>
<hl-agent from="worker" pane="pane:..." state="exited"/>
```

`state` is `done`, `blocked`, or `exited`; `kind` appears only for blocked when
known. Each entry into done or blocked reports once; leaving to idle/working
re-arms it. Nothing is reported until `start` has returned. Agents named with
`rename` never report. After `rename --clear` on a started agent, reports
continue with `from=""`.

## Persistence

Registrations (pane, name, kind, report target) are written to
`<root>/agents.json` after every change (temp file, then rename). The file is
not rewritten while the server shuts down, so it keeps the names that were
live at that moment.

At startup, after sessions are restored, the server reads the file. Session
restore keeps pane IDs, and it only brings back panes that were running and
either have no command (a new default shell) or were created with `--resume`
(the command is run again). A registration is restored only when its pane is
running again and is a `--resume` pane with a command. All other entries are
dropped and the file is rewritten:

- a pane restored as a new default shell no longer runs the agent, so its
  name is dropped (Herdr: a name follows the live occupant);
- a pane that was not restored has no name to carry;
- a report target that no longer exists is removed from the entry.

An agent typed into a `--resume` shell pane with `agent start` is not running
after the restart either, but its name is restored, because the server cannot
tell that case from an agent that is the pane's command.

## Wire

- Capability: `agents_v1` (`wire::CAPABILITY_AGENTS`), listed in
  `ServerStatus.capabilities`. The CLI checks it before sending.
- Capability `agents_v2` (`wire::CAPABILITY_AGENTS_V2`) covers `Focus`, `Read`,
  and the three `Pane*` requests; the CLI checks it for `agent focus`,
  `agent read`, and the pane helpers.
- `Request::Agent(agents::AgentRequest)` with variants `Start { name, kind,
  pane, args, timeout_ms, report_to }`, `List`, `Get { target }`, `Rename {
  target, name: Option }`, `Prompt { target, text, wait, until, timeout_ms }`,
  `SendKeys { target, keys }`, `Wait { target, until, timeout_ms }`,
  `Explain { target }`, `Manifests`, `ReloadManifests`, `Focus { target }`,
  `Read { target, source, lines, ansi }`, `PaneSendText { pane, text }`,
  `PaneRun { pane, command }`, `PaneWaitOutput { pane, text, lines,
  timeout_ms }`.
- `Explain`, `Manifests`, `ReloadManifests` need capability
  `agent_detection_v1` (`wire::CAPABILITY_AGENT_DETECTION`); the CLI checks it
  for those commands.
- `Response::Agent(agents::AgentResponse)`: `Agent(AgentInfo)` for most
  requests, `Agents(Vec<AgentInfo>)` for `List`,
  `Explanation(Box<AgentExplanation>)` for `Explain`,
  `Manifests(detect::ManifestReport)` for `Manifests` and `ReloadManifests`,
  `Text(String)` for `Read`, `Pane(PaneReply { pane, line })` for the pane
  helpers.
- `AgentInfo`: `pane`, `session`, `window`, `name`, `kind` (registered kind),
  `app` (from program status records, or the detected agent id), `state`,
  `blocked_kind`, `cwd`, `report_to`.
- `AgentExplanation`: `agent` (`AgentInfo`), `source` (`reported`, `screen`,
  `output_timing`), `detection` (`detect::PaneDetection`: `agent`, `held`,
  `reported`, `explanation`).
- `ManifestReport`: `override_dir`, `agents` (`agent`, `label`, `source`,
  `version`, `shadowed_builtin_version`, `unverified`, `rules`), `warnings`.
- `list` returns panes with a registry entry (named, or kept for its report
  target) plus running panes that have program status records, including the
  detected record described below. A pane running an agent that was never
  named shows up once it is identified and its screen is classified.

### Detected record

When a running pane has no OSC records and screen detection holds a state,
`PaneInfo.program_records` and `PaneActivityInfo.program_records` contain
exactly one synthetic record: `id` = `@detect` (`detect::DETECT_RECORD_ID`),
`app` = the manifest agent id, `state` = working, blocked, or idle, `kind` set
for blocked. `@` is not allowed in OSC 7501 ids, so a reported record can never
have this id. The record is never mixed with reported records: as soon as the
pane reports anything, only reported records are listed. It is not stored with
the reported records and is not sent in `program_status_changed` events, which
stay OSC-only; watch `pane_activity_changed` for detected changes. The record
keeps the source state: it says `idle` while `PaneInfo.activity` is `Done`.
- Event `agent_changed` on the pane, data `{change: "registered" | "renamed" |
  "released", name, kind | previous}`. No event is emitted when a name is
  dropped because the pane ended (`pane_exited`/`pane_closed` cover that).

## What the TUI can read

- `PaneInfo.agent_name: Option<String>` and
  `PaneActivityInfo.agent_name: Option<String>` (both `#[serde(default)]`),
  filled by the server wherever it builds those structs. The name is part of
  the pane info revision, so conditional pane requests see renames.
- `PaneInfo.activity` / `PaneActivityInfo.activity` already include screen
  detection and the done/seen rule: `PaneActivity::Done` means an unseen
  completion. The seen flag is part of the pane info revision. No model struct
  or `ConnectionArgs` field was added for this work.
- `program_records`: a record with id `@detect` means "detected from the
  screen", and its `app` is the agent id. Any other id was reported by the
  program.
- `hl_mux::agents::{agent_request, AgentRequest, AgentResponse, AgentInfo,
  AgentExplanation, StateSource, AgentState, agent_state, AGENT_KINDS,
  valid_agent_name, override_dir, ReadSource, PaneReply, pane_request, SKILL,
  install_skill}` are public; call
  `agent_request(&client, AgentRequest::List)` rather than re-deriving state.

## Files

- `crates/mux/src/agents.rs`: kind table, validation, state mapping,
  `Completion` (done/seen), registry and its `agents.json` store, loaded
  manifest set and override directory (`AgentService`), server logic (generic
  over the `AgentHost` trait), read sources, pane helpers, reporter task,
  skill install, CLI.
- `crates/mux/skill/SKILL.md`: the skill file.
- `crates/mux/src/detect.rs`: classifier, plus `PaneDetector` (per-pane
  identity, rate limit, held state) and the activity/record mapping.
- `crates/mux/src/server.rs`: `agents` field on `ServerState`, `detect` and
  `completion` fields on `PaneCore`, `impl AgentHost for ServerState`, one
  dispatch arm, `spawn_reporter`, `agents::restore` after `restore_sessions`,
  `agents.freeze()` at shutdown, capability strings, the detection hook and
  `agents.note_output()` in `process_pane_output`, `detect_pane_locked` /
  `schedule_pane_detection` / `detect_pane_now`, `visible_program_records`,
  one branch in `pane_activity_with_record`, `raw_pane_activity` and the
  `Completion` calls in `pane_activity` / `queue_pane_activity`,
  `mark_focused_pane_seen` after the `Focus` request.
- `crates/mux/src/wire.rs`: `CAPABILITY_AGENTS`, `CAPABILITY_AGENT_DETECTION`,
  `CAPABILITY_AGENTS_V2`, `Request::Agent`, `Response::Agent`.
- `crates/mux/src/cli.rs`: `MuxCommand::Agent`, the local `explain --file` and
  `skill` path before connecting, `key_bytes` made `pub(crate)`,
  `PaneCommand::{SendText, Run, WaitOutput}`.
- `crates/mux/src/model.rs`: `PaneInfo.agent_name`,
  `PaneActivityInfo.agent_name`.
- `crates/mux/tests/agents.rs`: integration tests.

## Verification

- Unit tests in `agents.rs`: names, kind table, timeout range, key validation,
  registry resolution and uniqueness, state mapping, report format, paste
  bytes, CLI arguments, `state_source`, the local `explain --file` path;
  `Completion` transitions; launch failure lines; read sources on a `vt100`
  screen; clearing a name with and without a report target; restore from
  `agents.json` against a fake host (resumed, new shell, exited, missing
  pane, duplicate name, missing report target, frozen store); arguments of the
  new commands and pane helpers; the skill file (every command line parsed,
  codes and kinds listed, install and `--force`).
- Integration tests in `tests/agents.rs` against an in-process server with real
  panes (`cmd.exe` on Windows, `/bin/sh` elsewhere; only Windows was run):
  naming, uniqueness, rename, clear, list/get JSON, `agent_name` in pane
  activities, name dropped on pane close, prompt and keys arriving as shell
  input, wait/timeout/blocked driven by OSC 7501, and a full start -> prompt
  --wait -> done report -> exited report cycle using a stub `pi` script.
- Screen detection, same harness, with stub scripts that print the fixture
  screens from `crates/mux/detect/fixtures/` and emit no OSC status unless
  stated: a stub `claude` started with `agent start` is ready on a detected
  idle screen; state and pane activity go idle -> working -> blocked -> done;
  `wait --until blocked` returns from detection; the blocked report reaches
  the report pane; `prompt` is refused while blocked; an OSC `working` report
  overrides the blocked screen and detection resumes after OSC `clear`;
  `explain` returns the matched rule id and the source; the `@detect` record
  and `PaneInfo.agent_name` are present; a stub `codex` showing an
  approval prompt makes `start` fail with `agent_not_ready`; an override
  `claude.json` changes the state after `reload-manifests` and an invalid
  `codex.json` is reported as a warning; a script that only sets the title
  `Claude Code` is listed as an unnamed claude agent and keeps its identity
  when the title changes; a plain shell that prints `esc to interrupt` gets no
  record.
- Done/seen: a detected completion is `done` in `get`, `list`, `wait`, and
  both pane activity structs, `wait --until idle` times out, the done report
  arrives, capture does not change it, the `Focus` request and `agent focus`
  turn it into `idle`; the same for OSC `done` and OSC `idle` after working or
  blocked; with a 700 ms idle timeout a named shell becomes `done` and an
  unnamed one `idle`.
- Persistence: two named panes, server stopped and started on the same root;
  the `--resume` pane keeps its name and pane ID, the other name is gone and
  removed from `agents.json`.
- `rename --clear` on a started agent keeps kind and report target, frees the
  name, and the next done report arrives with `from=""`.
- `start`: refused on a pane with a detected agent, refused after about 3 s on
  a pane that keeps printing (nothing typed), `agent_not_ready` and no name
  when the executable does not exist.
- Read sources and pane helpers: line counts per source, `run`, `send-text`
  without Enter, `wait-output` on existing and later output, `timeout`,
  `--lines` limit, empty text, unknown pane, pane closed while waiting; reads
  leave a `done` agent `done`.
- `cargo clippy -p hl-mux --all-targets -- -D warnings` and
  `cargo test -p hl-mux`.
- Not run: the commands through the `hyperlattice` binary (it lives in
  `crates/tui`). Their argument parsing and the local paths are unit
  tested; the server requests are tested through `MuxClient`. `--no-report`
  is only tested as an argument. Restore of a name into a pane that came back
  as a new default shell is covered by the unit test only: default-shell panes
  do not spawn in the Windows test setup.

## Known gaps

- Screen detection only covers agents with a manifest (claude, codex, devin,
  gemini, cursor, opencode, copilot, amp, pi, grok, droid). Kinds kiro, qwen,
  cline, hermes, kilo have none, and panes that are not identified, fall back
  to output timing: `working` means output within the server idle timeout
  (default 30 s) and `idle`/`done` means quiet for that long.
- Manifests for amp, pi, grok, droid have only working rules, and devin and
  copilot have no idle rule. For those, idle is never detected; after the
  working rule stops matching for 1.5 s the pane falls back to output timing.
- No builtin manifest was checked against a live screen of the real tool.
- `start` readiness when nothing is reported or detected is "output was
  produced after the command, then 2 s of silence" (checked every 250 ms). A
  slow-starting agent can be reported ready early. A failed launch is caught
  only when the shell prints one of the listed messages with the executable
  name after the echoed command line.
- `start` does not know which process owns the pane foreground. A quiet
  full-screen program that is not an identified agent (an editor, a pager)
  passes the checks and gets the command typed into it.
- A stale OSC status record left by an agent that exited without clearing it
  makes `start` refuse the pane (`agent_pane_busy`).
- An agent process exiting back to its shell is not detected; the name and the
  `exited` report follow the pane, not the process. Screen detection was not
  used for this: several manifests match nothing while the agent is idle, and
  agents such as Claude Code replace their title with a task summary, so
  "title and rules stopped matching" is not a reliable exit signal. A pane
  started with `agent start` keeps being classified with that kind's rules
  after the agent exits.
- `Error` is only ever reported, never detected.
- A hand-launched, unnamed agent whose manifest has no idle rule completes
  through output timing as `Working -> Running -> Idle`; that is reported as
  `done`. An unnamed pane that only ever shows `Running` never becomes `done`.
- A named pane on output timing becomes `done` after every burst of output,
  including output the agent did not cause.
- The seen state is one flag per pane on the server. Herdr also tracks viewed
  completions per TUI client; that is not ported.
- Argument quoting for `start` is single quotes on Unix and double quotes on
  Windows; it is not shell-aware (PowerShell vs cmd).
- `--machine` with `agent start --no-report` is still rejected by
  `crates/tui/src/machine.rs` when `$HL_MUX_PANE` is set, because that check
  only looks at `--report-to`; unset the variable or pass `--report-to`.
- `pane wait-output` has no `--regex` and no `--source`; it always searches
  unwrapped recent output. It wakes on output of any pane, not only its own.
- `read --format ansi` does not unwrap rows.
- Errors are printed as `code: message` text, not as Herdr's JSON error
  object.
- Not ported: `agent attach`, `pane send-keys` (use `mux send-key` or
  `agent send-keys`), `pane read` (use `agent read` with a pane ID), remote
  manifest updates.
- The CLI has no `--session` filter; pane targets resolve across sessions.
