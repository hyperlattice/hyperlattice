import { Outcome, useAction } from "./actions";
import { daemon, type Snapshot } from "./daemon";
import type { Go } from "./links";
import { Message } from "./LoopChannel";

export function InboxPage({ snapshot, now, go }: { snapshot: Snapshot; now: number; go: Go }) {
  const { progress, busy, run } = useAction();
  const invitations = [...snapshot.loops.values()].filter((l) => l.role && !l.joined);
  return (
    <div className="page">
      <h1>Inbox</h1>
      {invitations.map((l) => (
        <section key={l.id}>
          <button onClick={() => go({ kind: "loop", loop: l.id })}>
            Review invitation to {l.name}
          </button>
        </section>
      ))}
      <p className="detail">
        {snapshot.inbox.length
          ? "Choose which messages to pass to your agents. The first answer counts."
          : "No messages need approval."}
      </p>
      <Outcome of={progress} />
      {snapshot.inbox.map(({ loop_id, post }) => (
        <section className="narrow" key={post.id}>
          <button onClick={() => go({ kind: "loop", loop: loop_id })}>
            {snapshot.loops.get(loop_id)?.name ?? "Open loop"}
          </button>
          <Message post={post} snapshot={snapshot} now={now} />
          <div className="row">
            {[true, false].map((approve) => (
              <button
                key={String(approve)}
                disabled={busy}
                className={approve ? "primary" : ""}
                onClick={() =>
                  void run(async () => {
                    await daemon.decide(post.id, approve);
                    return undefined;
                  })
                }
              >
                {approve ? "Approve" : "Reject"}
              </button>
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}
