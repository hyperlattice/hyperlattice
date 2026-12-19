---
name: hyperlattice-mux
description: Drive other coding agents and shells in hyperlattice mux panes. Use when you need a helper agent in another pane, need to run a command in a pane and wait for its output, or receive an <hl-agent .../> line.
---

# hyperlattice mux

You are running inside a pane of the hyperlattice terminal multiplexer. Your own
pane ID is in `$HL_MUX_PANE`. Use the commands below to create panes, start
other agents in them, and exchange work with them.

A target is a live agent name or a pane ID. Pane IDs are printed by the
commands that create panes; the first six characters are enough.

## Start a helper agent

Create a pane next to yours. The command prints the new pane ID.

```
hyperlattice mux split --split right --block "$HL_MUX_PANE"
```

Start an agent in that pane and give it a name. The pane must be an idle shell.
Kinds: pi, claude, codex, gemini, cursor, devin, opencode, copilot, amp, grok,
droid, kiro, qwen, cline, hermes, kilo. Arguments after `--` go to the agent.

```
hyperlattice mux agent start helper --kind claude --pane 7c2e10
hyperlattice mux agent start reviewer --kind codex --pane 7c2e10 --timeout 60000 -- --model gpt-5
```

`start` returns JSON when the agent is ready for input. Names match
`[a-z][a-z0-9_-]{0,31}` and are unique.

## Give it work and wait

```
hyperlattice mux agent prompt helper "run the unit tests and summarize the failures"
hyperlattice mux agent wait helper --until done --until blocked --timeout 600000
```

Or in one call, which also checks that the agent started working:

```
hyperlattice mux agent prompt helper "run the unit tests and summarize the failures" --wait --timeout 600000
```

States: `working`, `blocked` (the agent asks for approval or input), `done`
(finished, nobody has looked yet), `idle` (finished and seen), `error`,
`unknown`. Without `--until`, a wait ends on idle, done, or blocked. Check the
`state` field of the JSON that the command prints.

## Read the result

```
hyperlattice mux agent read helper
hyperlattice mux agent read helper --source recent-unwrapped --lines 200
hyperlattice mux agent read helper --source visible
```

Reading does not mark a `done` agent as seen. Do that when you have taken its
result:

```
hyperlattice mux agent focus helper
```

## Answer a blocked agent

`prompt` is refused with `agent_blocked` while the agent is blocked. Read the
screen, then answer with keys. Keys: single characters, `enter`, `tab`, `esc`,
`space`, `backspace`, arrows (`up`, `down`, `left`, `right`), `ctrl+c`.

```
hyperlattice mux agent read helper --source visible
hyperlattice mux agent send-keys helper enter
hyperlattice mux agent send-keys helper down enter
hyperlattice mux agent send-keys helper esc
```

## Reports

An agent you started reports to your pane on its own. When it becomes done or
blocked, or its pane ends, one line is typed into your input:

```text
<hl-agent from="helper" pane="pane:7c2e10..." state="done"/>
<hl-agent from="helper" pane="pane:7c2e10..." state="blocked" kind="permission"/>
<hl-agent from="helper" pane="pane:7c2e10..." state="exited"/>
```

When you receive such a line, read the agent and act on it. You do not need to
poll. To start an agent that does not report, or that reports elsewhere:

```
hyperlattice mux agent start quiet --kind pi --pane 7c2e10 --no-report
hyperlattice mux agent start worker --kind pi --pane 7c2e10 --report-to 3fa9c1
```

## Inspect and tidy up

```
hyperlattice mux agent list
hyperlattice mux agent get helper
hyperlattice mux agent rename 7c2e10 reviewer
hyperlattice mux agent rename reviewer --clear
hyperlattice mux pane close 7c2e10
```

## Plain shells

For commands that are not agents, type into a pane and wait for text. The
match is a literal substring of one output line; there is no regex.

```
hyperlattice mux pane run 7c2e10 "cargo test --workspace"
hyperlattice mux pane wait-output 7c2e10 --match "test result:" --timeout 300000
hyperlattice mux pane send-text 7c2e10 "y"
```

## Another machine

Names and pane IDs belong to one mux server. To act on a saved machine, put
`--machine <label>` before `mux`. `agent start` then needs an explicit
`--report-to` with a pane ID of that machine, because `$HL_MUX_PANE` names a
local pane.

```
hyperlattice --machine buildbox mux agent list
hyperlattice --machine buildbox mux agent prompt helper "rebase onto main"
```

## Errors

A failed command prints a message that starts with a code:

- `agent_not_found`, `pane_not_found`: no such name or pane.
- `agent_name_taken`, `agent_name_invalid`, `agent_kind_unknown`,
  `agent_key_invalid`, `invalid_request`: fix the arguments.
- `agent_pane_busy`: the pane already hosts an agent or keeps printing output.
  Use another pane.
- `agent_not_ready`: the agent did not start (the message quotes the shell
  error) or it started blocked. Read the pane.
- `agent_blocked`: answer the agent with `send-keys` first.
- `agent_prompt_stalled`: no working state within 5 s of a prompt. Read the
  pane before sending again; the prompt may have arrived.
- `agent_exited`: the pane ended.
- `timeout`: the wait ran out. The agent may still be working.
