# Phase 0 notes

Answers collected on 2026-12-21. Items marked open were not tried.

## T3 Code inside the desktop app

Its server, at `http://127.0.0.1:3773`, sends `x-frame-options: DENY` and `frame-ancestors 'none'`. An `<iframe>` is ruled out, so Phase 4 needs a native child web view. **Open:** whether sign-in and keyboard shortcuts work there.

## Blocking a write before it happens

All five tools document a hook that can do it. None of these were run.

| Tool | Hook | How it blocks | Watch out for |
| --- | --- | --- | --- |
| [Claude Code](https://code.claude.com/docs/en/hooks.md) | `PreToolUse` | `permissionDecision: "deny"` | Can also pass `additionalContext` without blocking |
| [Codex](https://developers.openai.com/codex/hooks.md) | `PreToolUse` on `apply_patch`, `Edit`, `Write` | Deny decision | Errors and timeouts let the write through. People must trust the hook with `/hooks` |
| [Cursor](https://cursor.com/docs/hooks.md) | `preToolUse` on `Write` | `permission: "deny"` | `"ask"` is not enforced. Lets the write through on errors unless `failClosed` is set |
| [Devin](https://docs.devin.ai/cli/extensibility/hooks/lifecycle-hooks.md) | `PreToolUse` | Exit code 2 or a decision | Configured in `.devin/hooks.v1.json` |
| [Pi](https://unpkg.com/@earendil-works/pi-coding-agent@0.83.0/docs/extensions.md) | `tool_call` extension event | Return `{ block: true, reason }` | Needs an extension, not a config entry |

## Pi

MIT licensed; version 0.83.0 was checked. It has an RPC mode (`pi --mode rpc`) and an SDK. Sessions are JSONL trees in `~/.pi/agent/sessions`. Nothing public says whether Pi Roam accepts plugins.

## What session logs say about writes

- Claude Code logs each edit with its path, and lists the files a shell command changed.
- Codex logs a `FileChange` item with paths and times once an edit is done.
- `cursor-agent` and Devin log the path of each write. Cursor's log has no timestamps.
- T3 Code runs Claude Code and Codex sessions. Their logs name it, so its threads can be told apart.
- A thread's folder is not always where it writes. The daemon therefore watches every repository a thread touches.

## Open

- Watching a large repository on Windows: dropped events and CPU use.
- A 10,000-line file updating once a second in the Live tab.
- Interviews with five people who run more than one agent.
