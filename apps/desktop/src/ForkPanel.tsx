import { useState } from "react";
import { CopyButton, Outcome, useAction } from "./actions";
import { daemon } from "./daemon";
import { Forked, type ThreadId } from "./protocol";

export function useFork(thread: ThreadId) {
  const { progress, busy, run } = useAction();
  const [forked, setForked] = useState<Forked | null>(null);
  const start = () =>
    void run(async () => {
      setForked(null);
      setForked(await daemon.call({ method: "fork", params: { thread } }, Forked));
      return undefined;
    });
  return { progress, busy, forked, start, close: () => setForked(null) };
}

/** Says how to continue a teammate's thread here once it is packaged. */
export function ForkPanel({
  fork: { progress, busy, forked, close },
}: {
  fork: ReturnType<typeof useFork>;
}) {
  if (!forked) {
    if (!busy && progress.kind !== "failed") return null;
    return (
      <p className="banner">
        {busy && "Packaging the thread…"}
        <Outcome of={progress} />
      </p>
    );
  }
  return (
    <section className="fork" aria-label="Continue in my tool" role="status">
      <p>
        The thread is packaged. Run this command to restore it into a new folder and see how to
        start your tool there. The original doesn't change.
      </p>
      <div className="row">
        <code className="command">{forked.command}</code>
        <CopyButton text={forked.command} label="Copy command" />
        <button type="button" onClick={close}>
          Close
        </button>
      </div>
      <p className="detail">Package: {forked.package}</p>
      {forked.missing.length > 0 && (
        <details>
          <summary>What it leaves out ({forked.missing.length})</summary>
          <ul className="bullets">
            {forked.missing.map((reason) => (
              <li key={reason}>{reason}</li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
