import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { Outcome, useAction } from "./actions";
import { daemon, describe, type Snapshot } from "./daemon";
import type { Thread } from "./protocol";

export function EnvironmentTab({ thread, snapshot }: { thread: Thread; snapshot: Snapshot }) {
  const { settings } = snapshot;
  const current =
    settings?.environments[thread.id] ??
    (thread.tool === "t3_code" ? settings?.t3_code_url : "") ??
    "";
  const [draft, setDraft] = useState(current);
  const [problem, setProblem] = useState("");
  const { busy, run, progress } = useAction();
  const host = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = host.current;
    if (!node || !current) return;
    let open = true;
    const id = "environment-" + crypto.randomUUID();
    setProblem("");
    let chain = Promise.resolve();
    const observer = new ResizeObserver(() => {
      const { x, y, width, height } = node.getBoundingClientRect();
      chain = chain
        .then(async () => {
          if (open && width && height)
            await invoke("environment", { id, url: current, x, y, width, height });
        })
        .catch((error) => {
          if (open) setProblem(describe(error));
        });
    });
    observer.observe(node);
    return () => {
      open = false;
      observer.disconnect();
      void chain.then(() => invoke("close_environment", { id })).catch(() => {});
    };
  }, [current]);
  return (
    <>
      <form
        className="toolbar row"
        onSubmit={(e) => {
          e.preventDefault();
          if (settings)
            void run(async () => {
              const environments = { ...settings.environments };
              if (draft.trim()) environments[thread.id] = draft.trim();
              else delete environments[thread.id];
              await daemon.saveSettings({ ...settings, environments });
              return undefined;
            });
        }}
      >
        <input
          type="url"
          placeholder="Local web app or HTTPS URL"
          aria-label="Environment URL"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
        />
        <button disabled={busy}>Save and open</button>
        <Outcome of={progress} />
      </form>
      {current ? (
        <div className="tab" ref={host}>
          {problem && <p className="banner problem">{problem}</p>}
        </div>
      ) : (
        <p className="empty">Enter the address of T3 Code or code-server for this thread.</p>
      )}
    </>
  );
}
