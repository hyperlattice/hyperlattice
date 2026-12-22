import { Radio } from "lucide-react";
import { useRef } from "react";
import { Outcome, useAction } from "./actions";
import { daemon, type Snapshot } from "./daemon";
import type { Go } from "./links";
import type { Thread } from "./protocol";

/** Opens a thread's chat for others to join, after saying exactly what they get. */
export function ShareChat({
  thread,
  snapshot,
  go,
}: {
  thread: Thread;
  snapshot: Snapshot;
  go: Go;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const { progress, busy, run } = useAction();
  const { settings } = snapshot;
  if (!settings) return null;
  const open = settings.open_chats.includes(thread.id);
  const shared = thread.worktrees.some((id) => (settings.sharing[id] ?? "off") !== "off");
  const toggle = () =>
    void run(async () => {
      const others = settings.open_chats.filter((id) => id !== thread.id);
      await daemon.saveSettings({
        ...settings,
        open_chats: open ? others : [...others, thread.id],
      });
      return undefined;
    }).then((saved) => saved && shared && dialog.current?.close());

  return (
    <>
      <button
        type="button"
        className={open ? "quiet live" : "quiet"}
        onClick={() => dialog.current?.showModal()}
      >
        <Radio aria-hidden="true" />
        {open ? "Open to others" : "Share live"}
      </button>
      <dialog ref={dialog} aria-labelledby="share-title">
        <h2 id="share-title">{open ? "Others can join this chat" : "Let others join this chat?"}</h2>
        <p>
          People who can see this thread's worktree can read the chat as it happens and write in it.
          What they write waits here until you approve it. Only then does your agent get it.
        </p>
        <ul className="bullets">
          <li>
            <b>They see</b> your messages, the agent's answers and thoughts, the commands it runs
            and the names of shared files.
          </li>
          <li>
            <b>They don't see</b> what commands print, what files contain, or the names of files you
            don't share.
          </li>
          <li>
            Text that looks like a key or password is removed. This doesn't catch everything, so
            don't open a chat that has secrets in it.
          </li>
        </ul>
        {!shared && (
          <p className="callout">
            <span>
              Sharing is off for this thread's worktree, so nobody can join until you also share it.
            </span>
            <button type="button" onClick={() => go({ kind: "settings", section: "sharing" })}>
              Sharing settings
            </button>
          </p>
        )}
        <div className="row end">
          <Outcome of={progress} />
          <button type="button" onClick={() => dialog.current?.close()}>
            Close
          </button>
          <button type="button" className="primary" disabled={busy} onClick={toggle}>
            {open ? "Stop sharing" : "Let others join"}
          </button>
        </div>
      </dialog>
    </>
  );
}
