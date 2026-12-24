import type { ScopedThreadRef, ProjectScript } from "@t3tools/contracts";
import { useEffect } from "react";
import { create } from "zustand";

export const commands = {
  Terminal: "",
  Codex: "codex",
  "Claude Code": "claude",
  Gemini: "gemini",
  Pi: "pi",
  "Cursor Agent": "cursor-agent",
};
type Request = ScopedThreadRef & { name: keyof typeof commands };
const useLaunch = create<{ pending: Request | null }>(() => ({ pending: null }));

export function launch(request: Request) {
  useLaunch.setState({ pending: request });
  window.setTimeout(() => {
    if (useLaunch.getState().pending === request) useLaunch.setState({ pending: null });
  }, 15000);
}

export function useLaunchTerminal(
  ref: ScopedThreadRef | null,
  ready: boolean,
  run: (
    script: ProjectScript,
    options: {
      preferNewTerminal: boolean;
      rememberAsLastInvoked: boolean;
      shellHistory: "preserve";
    },
  ) => Promise<void>,
) {
  const pending = useLaunch((s) => s.pending);
  useEffect(() => {
    if (
      !ready ||
      !pending ||
      pending.threadId !== ref?.threadId ||
      pending.environmentId !== ref.environmentId ||
      useLaunch.getState().pending !== pending
    )
      return;
    useLaunch.setState({ pending: null });
    void run(
      {
        id: "launcher",
        name: pending.name,
        command: commands[pending.name],
        icon: "play",
        runOnWorktreeCreate: false,
      },
      { preferNewTerminal: true, rememberAsLastInvoked: false, shellHistory: "preserve" },
    );
  }, [ref, ready, run, pending]);
}
