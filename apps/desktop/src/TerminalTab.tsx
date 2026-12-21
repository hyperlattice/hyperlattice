import { Channel, invoke } from "@tauri-apps/api/core";
import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { useEffect, useRef, useState } from "react";
import { describe, type Snapshot } from "./daemon";
import type { Thread } from "./protocol";

type Action = { input: string } | { resize: { rows: number; cols: number } } | "detach";
export function TerminalTab({ thread, snapshot }: { thread: Thread; snapshot: Snapshot }) {
  const ref = useRef<HTMLDivElement>(null);
  const [problem, setProblem] = useState("");
  const [attempt, retry] = useState(0);
  const cwd =
    thread.cwd ?? thread.worktrees.flatMap((id) => snapshot.worktrees.get(id)?.path ?? [])[0];
  useEffect(() => {
    const node = ref.current;
    if (!node || !cwd) return;
    const id = crypto.randomUUID();
    const term = new Terminal({ cursorBlink: true, fontSize: 14, scrollback: 10000 });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(node);
    fit.fit();
    let active = true;
    const output = new Channel<number[]>();
    output.onmessage = (bytes) => {
      if (active) term.write(Uint8Array.from(bytes));
    };
    const report = (e: unknown) => {
      if (active) setProblem(describe(e));
    };
    const send = (action: Action) => invoke<void>("terminal_send", { id, action });
    const dimensions = () => ({ rows: term.rows, cols: term.cols });
    const observer = new ResizeObserver(() => fit.fit());
    setProblem("");
    let queued = Promise.resolve()
      .then(async () => {
        if (!active) return;
        await invoke("terminal_open", {
          open: { thread: thread.id, cwd, id, ...dimensions() },
          output,
        });
        if (!active) return;
        observer.observe(node);
        term.focus();
      })
      .catch(report);
    const enqueue = (action: Action) => {
      queued = queued.then(() => send(action)).catch(report);
    };
    term.onData((input) => enqueue({ input }));
    term.onResize(() => enqueue({ resize: dimensions() }));
    return () => {
      active = false;
      observer.disconnect();
      term.dispose();
      enqueue("detach");
    };
  }, [thread.id, cwd, attempt]);
  if (!cwd) return <p className="empty">This thread has no local folder.</p>;
  return (
    <>
      <div className="toolbar">
        Local shell · {cwd} · Run claude, codex, grok or pi here. Switching tabs keeps the shell
        running.
      </div>
      {problem && (
        <div className="banner problem">
          {problem}
          <button onClick={() => retry(attempt + 1)}>Reconnect</button>
        </div>
      )}
      <div className="terminal" ref={ref} />
    </>
  );
}
