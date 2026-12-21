import { useState } from "react";
import * as v from "valibot";
import { Outcome, useAct, useAction } from "./actions";
import { daemon, type Snapshot } from "./daemon";
import { ago, distance } from "./format";
import type { Go } from "./links";
import { isHere, threadName } from "./people";
import { type ActivityKind, Digest, type LoopView } from "./protocol";

type LoopProps = { loop: LoopView; snapshot: Snapshot; now: number };

const ACTIVITIES = [
  { kind: "writing", name: "Writing" },
  { kind: "next", name: "About to write" },
  { kind: "reading", name: "Reading" },
] as const satisfies readonly { kind: ActivityKind; name: string }[];

/** Who is in which file right now. */
export function LoopFiles({ loop, snapshot, now }: LoopProps) {
  return (
    <section>
      <h2>Files in use</h2>
      {loop.presence.length === 0 && <p className="detail">Nobody is working on a file.</p>}
      {ACTIVITIES.map(({ kind, name }) => {
        const files = loop.presence
          .filter((presence) => presence.kind === kind)
          .sort((a, b) => a.path.localeCompare(b.path));
        return (
          files.length > 0 && (
            <div key={kind}>
              <h3>{name}</h3>
              <ul className="rows">
                {files.map(({ thread, path, at }) => (
                  <li key={`${thread} ${path}`}>
                    <code>{path}</code>
                    <span className="name">{threadName(thread, snapshot)}</span>
                    <span className="detail">{ago(at, now)}</span>
                  </li>
                ))}
              </ul>
            </div>
          )
        );
      })}
    </section>
  );
}

/** What each thread is doing, in its own words where it has written any. */
export function LoopThreads({ loop, snapshot, now, go }: LoopProps & { go: Go }) {
  const digests = [...loop.digests].sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  return (
    <section>
      <h2>Threads</h2>
      {digests.length === 0 && (
        <p className="detail">Threads appear here once their machines share this repository.</p>
      )}
      <ul>
        {digests.map((digest) => {
          const thread = snapshot.threads.get(digest.thread);
          return (
            <li key={digest.thread} className="card">
              <div className="heading">
                <h3>{threadName(digest.thread, snapshot)}</h3>
                {thread && (
                  <button
                    type="button"
                    onClick={() =>
                      go({ kind: "thread", machine: thread.machine, thread: thread.id })
                    }
                  >
                    Watch
                  </button>
                )}
              </div>
              <p className="prose">{digest.summary ?? digest.goal}</p>
              <Details name="Plan" items={digest.plan} />
              <Details name="Files" items={digest.files} />
              <p className="detail">Updated {distance(digest.updated_at, now)}</p>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

function Details({ name, items }: { name: string; items: string[] }) {
  if (items.length === 0) return null;
  return (
    <details>
      <summary>
        {name} ({items.length})
      </summary>
      <ul className="bullets">
        {items.map((item, index) => (
          // Two steps of a plan can read the same.
          <li key={`${index} ${item}`}>{item}</li>
        ))}
      </ul>
    </details>
  );
}

export function LoopClaims({ loop, snapshot, now }: LoopProps) {
  const { progress, busy, act } = useAct();
  const claims = loop.claims.filter((claim) => Date.parse(claim.expires_at) > now);
  return (
    <section>
      <h2>Claimed files</h2>
      <p className="detail">
        A claim says which files a thread intends to change. It warns others and locks nothing.
      </p>
      <ul>
        {claims.map((claim) => (
          <li key={claim.id} className="card">
            <p>
              {claim.globs.map((glob) => (
                <code key={glob}>{glob} </code>
              ))}
            </p>
            <p>
              <span className="name">{threadName(claim.thread, snapshot)}</span>
              {claim.note && `: ${claim.note}`}
            </p>
            <div className="row">
              <span className="detail">Ends {distance(claim.expires_at, now)}</span>
              {isHere(snapshot, claim.machine) && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    void act(`release ${claim.id}`, () => ({
                      loop_id: loop.id,
                      action: { do: "release", claim: claim.id },
                    }))
                  }
                >
                  Release
                </button>
              )}
            </div>
          </li>
        ))}
      </ul>
      {claims.length === 0 && <p className="detail">Nothing is claimed.</p>}
      <Outcome of={progress} />
    </section>
  );
}

const SharedDigest = v.object({ recipient: v.string(), digest: Digest });

export function SentDigests({ loop }: { loop: LoopView }) {
  const { progress, busy, run } = useAction();
  const [sent, setSent] = useState<v.InferOutput<typeof SharedDigest>[] | null>(null);
  const load = () =>
    void run(async () => {
      const call = { method: "sent_digests", params: { loop_id: loop.id } } as const;
      setSent(await daemon.call(call, v.array(SharedDigest)));
      return undefined;
    });
  return (
    <section>
      <h2>Shared digests</h2>
      <p className="detail">
        Preview what each machine can receive under your current settings. Review the text
        for secrets that automatic filtering may have missed.
      </p>
      <div className="row">
        <button type="button" disabled={busy} onClick={load}>
          {sent ? "Refresh preview" : "Preview digests"}
        </button>
        <Outcome of={progress} />
      </div>
      {sent?.length === 0 && <p className="detail">No digests are shared right now.</p>}
      {sent?.map(({ recipient, digest }, index) => (
        <div key={index}>
          <strong>{recipient}</strong>
          <pre>{JSON.stringify(digest, null, 2)}</pre>
        </div>
      ))}
    </section>
  );
}
