import type { ScopedThreadRef, ProjectScript } from "@t3tools/contracts";
import { useEffect } from "react";
import { create } from "zustand";

/** What a terminal starts with. An empty command is only a terminal. */
export type Command = { name: string; command: string };
type Request = ScopedThreadRef & Command;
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
        command: pending.command,
        icon: "play",
        runOnWorktreeCreate: false,
      },
      { preferNewTerminal: true, rememberAsLastInvoked: false, shellHistory: "preserve" },
    );
  }, [ref, ready, run, pending]);
}
