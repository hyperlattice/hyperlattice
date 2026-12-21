import { invoke } from "@tauri-apps/api/core";
import { Outcome, useAction } from "./actions";
import type { Worktree } from "./protocol";

export function OpenIn({ worktree }: { worktree: Worktree }) {
  const { busy, run, progress } = useAction();
  if (!worktree.path) return null;
  return (
    <>
      <select
        aria-label="Open in"
        disabled={busy}
        value=""
        onChange={(e) => {
          const editor = e.target.value;
          void run(async () => {
            await invoke("open_in", { editor, path: worktree.path });
            return undefined;
          });
        }}
      >
        <option value="" disabled>
          Open in…
        </option>
        <option value="code">VS Code</option>
        <option value="cursor">Cursor</option>
        <option value="ghostty">Ghostty</option>
      </select>
      <Outcome of={progress} />
    </>
  );
}
