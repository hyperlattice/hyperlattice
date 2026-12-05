#!/usr/bin/env python3
import json, os, shutil, sys
from pathlib import Path

root = Path(sys.argv[1] if len(sys.argv) > 1 else "/tmp/hl-bench/corpus")
count = int(sys.argv[2]) if len(sys.argv) > 2 else 200
turns = int(sys.argv[3]) if len(sys.argv) > 3 else 60
detail_lines = int(sys.argv[4]) if len(sys.argv) > 4 else 24
if root.exists():
    shutil.rmtree(root)
codex_day = root / "codex" / "sessions" / "2026" / "01" / "01"
claude_project = root / "claude" / "projects" / "project"
codex_day.mkdir(parents=True)
claude_project.mkdir(parents=True)
(root / "data").mkdir()
(root / "config").mkdir()

def q(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)

def tool_output(index, turn):
    lines = [f"running tests for session {index:04} turn {turn}"]
    for line in range(detail_lines):
        lines.append(f"test module_{line}::case_{turn} ... ok ({line * 3 + turn} ms) src/parser.rs:{line + 10}")
    return "\n".join(lines) + "\n"

def write_codex(index):
    parts = [q({"type":"session_meta","payload":{"id":f"session-{index}","cwd":f"/code/project-{index%12}"}}) + "\n"]
    # Header scans must skip irrelevant records before finding the first user message.
    for line in range(24):
        parts.append(q({"type":"noise","payload":{"line":line,"text":"x"*120,"index":index}})+"\n")
    for turn in range(turns):
        call = f"call-{index}-{turn}"
        parts.append(q({"type":"turn_context","payload":{"turn_id":f"turn-{turn}","cwd":"/code"}})+"\n")
        prompt = f"Turn {turn}: please add retry backoff to the client for session {index:04} and explain why"
        if index == 37 and turn == 3:
            prompt += "; unique needle session 00037"
        parts.append('{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":'+q(prompt)+"}]}}\n")
        thought = f"**Planning** I should inspect the request path and the retry loop in turn {turn}."
        parts.append('{"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":'+q(thought)+"}]}}\n")
        arguments = q({"cmd":f"cargo test -p client retry_{turn}"})
        parts.append('{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":'+q(arguments)+f',"call_id":"{call}"'+"}}\n")
        parts.append('{"type":"response_item","payload":{"type":"function_call_output","call_id":"'+call+'","output":'+q(tool_output(index,turn))+"}}\n")
        parts.append(q({"type":"event_msg","payload":{"type":"token_count","info":{"total":turn*1000}}})+"\n")
        answer = f"Done with turn {turn} of session {index:04} handled. I changed `src/client.rs` so requests back off exponentially with jitter, and the tests pass."
        parts.append('{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":'+q(answer)+"}]}}\n")
    path = codex_day / f"rollout-2026-01-01T00-00-00-{index:05}.jsonl"
    path.write_text("".join(parts))
    ts = 1767225600 + index
    os.utime(path, (ts, ts))

def write_claude(index):
    parts=[]
    for line in range(24):
        parts.append(q({"type":"noise","line":line,"text":"x"*120})+"\n")
    for turn in range(turns):
        prompt = f"Turn {turn}: why does parser.rs reject the input in session {index:04}?"
        if index == 37 and turn == 4:
            prompt += "; unique needle session 00037"
        parts.append(q({"type":"user","cwd":"/code/project","isSidechain":False,"isMeta":False,"message":{"role":"user","content":prompt}})+"\n")
        answer = f"Checking the tokenizer for turn {turn}; the parser drops trailing commas."
        parts.append(q({"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Look at the lexer first."},{"type":"text","text":answer},{"type":"tool_use","id":f"t{turn}","name":"Bash","input":{"command":"cargo test parser"}}]}})+"\n")
        parts.append(q({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":f"t{turn}","content":tool_output(index,turn)}]}})+"\n")
    path = claude_project / f"session-{index:05}.jsonl"
    path.write_text("".join(parts))
    ts = 1767225600 + index
    os.utime(path, (ts, ts))

for index in range(count):
    write_codex(index)
    write_claude(index)
(root / "codex" / "session_index.jsonl").write_text("")
ts = 1767225600
os.utime(root / "codex" / "session_index.jsonl", (ts,ts))
(root / "data" / "accounts.toml").write_text(f'codex-main = "{root}/codex"\nclaude-main = "{root}/claude"\n')
print(root)
