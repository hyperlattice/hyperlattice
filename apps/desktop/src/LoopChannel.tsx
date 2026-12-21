import { useState } from "react";
import * as v from "valibot";
import { Outcome, useAct } from "./actions";
import type { Snapshot } from "./daemon";
import { distance } from "./format";
import { allows } from "./LoopPage";
import { personOf, threadName } from "./people";
import { type LoopView, type Mention, type Post, PostId } from "./protocol";

export function Message({ post, snapshot, now }: { post: Post; snapshot: Snapshot; now: number }) {
  return (
    <article>
      <b>
        {post.thread
          ? threadName(post.thread, snapshot)
          : personOf(snapshot.machines.get(post.machine))}
      </b>
      <span className="detail"> · {distance(post.at, now)}</span>
      {post.to.length > 0 && (
        <p className="detail">
          {post.to
            .map((m) =>
              "person" in m
                ? "@" + personOf(snapshot.machines.get(m.person))
                : "@" + threadName(m.thread, snapshot),
            )
            .join(", ")}
        </p>
      )}
      <p className="prose">{post.text}</p>
    </article>
  );
}

export function LoopChannel({
  loop,
  snapshot,
  now,
}: {
  loop: LoopView;
  snapshot: Snapshot;
  now: number;
}) {
  const [text, setText] = useState("");
  const [to, setTo] = useState<Mention[]>([]);
  const { act, busy, progress } = useAct();
  const machine = snapshot.status?.machine.id;
  const choices = [
    ...loop.members.map((m) => ({ id: m.machine, name: m.name, mention: { person: m.machine } })),
    ...loop.digests.map((d) => ({ id: d.thread, name: d.title, mention: { thread: d.thread } })),
  ];
  return (
    <section>
      <h2>Channel</h2>
      {loop.joined && machine && allows(loop.role, "participant") && (
        <form
          className="stack"
          onSubmit={(e) => {
            e.preventDefault();
            void act(JSON.stringify([text, to]), () => ({
              loop_id: loop.id,
              action: {
                do: "post",
                machine,
                id: v.parse(PostId, crypto.randomUUID()),
                thread: null,
                at: new Date().toISOString(),
                text: text.trim(),
                to,
              },
            })).then((ok) => {
              if (ok) {
                setText("");
                setTo([]);
              }
            });
          }}
        >
          <textarea
            rows={3}
            disabled={busy}
            placeholder="Share a note with the loop"
            aria-label="Message"
            value={text}
            onChange={(e) => setText(e.target.value)}
          />
          <details>
            <summary>@ Mention {to.length || "people or agents"}</summary>
            {choices.map((c) => (
              <label className="check" key={c.id}>
                <input
                  type="checkbox"
                  disabled={busy}
                  checked={to.some((m) => ("person" in m ? m.person : m.thread) === c.id)}
                  onChange={(e) =>
                    setTo(
                      e.target.checked
                        ? [...to, c.mention]
                        : to.filter((m) => ("person" in m ? m.person : m.thread) !== c.id),
                    )
                  }
                />
                {c.name}
              </label>
            ))}
          </details>
          <div className="row">
            <button className="primary" disabled={busy || !text.trim()}>
              Post
            </button>
            <Outcome of={progress} />
          </div>
        </form>
      )}
      <ul>
        {loop.posts
          .slice()
          .reverse()
          .map((post) => (
            <li className="card" key={post.id}>
              <Message post={post} snapshot={snapshot} now={now} />
            </li>
          ))}
      </ul>
      {!loop.posts.length && <p className="detail">No messages yet.</p>}
    </section>
  );
}
