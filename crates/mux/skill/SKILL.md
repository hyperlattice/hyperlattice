---
name: hyperlattice-mux
description: Drive other coding agents and shells in hyperlattice mux panes. Use when you need a helper agent in another pane, need to run a command in a pane and wait for its output, or receive an <hl-agent .../> line.
---

# hyperlattice mux

Split beside your pane, then use the returned idle pane ID in place of `7c2e10`.
Target helpers by name or pane ID. Pass agent arguments after `--`.
Kinds: pi, claude, codex, gemini, cursor, devin, opencode, copilot, amp, grok,
droid, kiro, qwen, cline, hermes, kilo.

```
hyperlattice mux split --split right --block "$HL_MUX_PANE"
hyperlattice mux agent start helper --kind claude --pane 7c2e10
hyperlattice mux agent prompt helper "run the unit tests and summarize the failures" --wait --timeout 600000
```

Read the returned `state`. If work is still running, wait for a report or use
an explicit wait. Inspect the result before marking it seen with `focus`.

```
hyperlattice mux agent wait helper --until done --until blocked --timeout 600000
hyperlattice mux agent read helper
hyperlattice mux agent read helper --source recent-unwrapped --lines 200
hyperlattice mux agent focus helper
```

## Answer a blocked agent

Read the actual prompt before sending keys. Check which choice is selected
and that you have authority to make it.

```
hyperlattice mux agent read helper --source visible
hyperlattice mux agent send-keys helper down enter
```

## Reports

On a report, read the named pane. Reports arrive automatically.

```text
<hl-agent from="helper" pane="pane:7c2e10..." state="done"/>
<hl-agent from="helper" pane="pane:7c2e10..." state="blocked" kind="permission"/>
<hl-agent from="helper" pane="pane:7c2e10..." state="exited"/>
```

To disable or redirect reports, choose one of these at startup.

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

Wait for a literal substring of one output line.

```
hyperlattice mux pane run 7c2e10 "cargo test --workspace"
hyperlattice mux pane wait-output 7c2e10 --match "test result:" --timeout 300000
hyperlattice mux pane send-text 7c2e10 "status"
```

## Another machine

Use that machine’s own pane ID for `--report-to`. `$HL_MUX_PANE` is local.

```
hyperlattice --machine buildbox mux agent list
```

## Errors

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
