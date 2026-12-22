import { type FormEvent, useState } from "react";
import { ConfirmButton, CopyLink, Outcome, useAct, useAction } from "./actions";
import { daemon, type Snapshot } from "./daemon";
import { worktreeName } from "./format";
import { LoopChannel } from "./LoopChannel";
import { LoopMembers } from "./LoopMembers";
import { LoopWarnings } from "./LoopWarnings";
import { LoopClaims, LoopFiles, LoopThreads, SentDigests } from "./LoopWork";
import type { Go } from "./links";
import { isHere } from "./people";
import type { LoopView, Role } from "./protocol";

export const MAX_NAME = 100;
export const MAX_BRIEF = 8000;

export const ROLE_NAMES = {
  viewer: "Viewer",
  participant: "Participant",
  editor: "Editor",
  admin: "Admin",
} satisfies Record<Role, string>;

/** Each role includes the ones before it. */
const ROLES: readonly Role[] = ["viewer", "participant", "editor", "admin"];

export function allows(role: Role | null, needed: Role) {
  return role !== null && ROLES.indexOf(role) >= ROLES.indexOf(needed);
}

export function LoopPage({
  loop,
  warning,
  snapshot,
  now,
  go,
}: {
  loop: LoopView;
  /** The warning to scroll to. */
  warning: string | null;
  snapshot: Snapshot;
  now: number;
  go: Go;
}) {
  const repo = [...snapshot.worktrees.values()].find((tree) => tree.repo.id === loop.repo)?.repo;
  return (
    <div className="page">
      <div className="heading">
        <h1>{loop.name}</h1>
        <CopyLink to={{ kind: "loop", loop: loop.id }} />
      </div>
      <p className="detail">
        {repo ? repo.name : "A repository that no agent has worked in here"}
        {loop.role && ` · You are ${ROLE_NAMES[loop.role].toLowerCase()}`}
      </p>
      {loop.role === null ? (
        <p className="banner">You are no longer in this loop. This is how it was when you left.</p>
      ) : (
        !loop.joined && <Invitation loop={loop} go={go} />
      )}
      <Brief loop={loop} />
      {loop.joined && <SharingHint loop={loop} snapshot={snapshot} go={go} />}
      <div className="columns">
        <div>
          <LoopWarnings loop={loop} wanted={warning} snapshot={snapshot} now={now} go={go} />
          <LoopFiles loop={loop} snapshot={snapshot} now={now} />
          <LoopThreads loop={loop} snapshot={snapshot} now={now} go={go} />
          <LoopClaims loop={loop} snapshot={snapshot} now={now} />
        </div>
        <div>
          <LoopChannel loop={loop} snapshot={snapshot} now={now} />
          <LoopMembers loop={loop} snapshot={snapshot} go={go} />
          {loop.joined && <Trust loop={loop} />}
          {loop.joined && <SentDigests loop={loop} />}
        </div>
      </div>
    </div>
  );
}

/** Another machine added this one. Nothing happens until its person agrees. */
function Invitation({ loop, go }: { loop: LoopView; go: Go }) {
  const { progress, busy, run } = useAction();
  const decline = useAct();
  const admins = loop.members.filter(({ role }) => role === "admin");
  const [admin] = admins;
  const who = admin && admins.length === 1 ? admin.name : "Someone";
  const here = daemon.getSnapshot().status?.machine.id;
  return (
    <section className="banner invitation" aria-label="Invitation">
      <span>
        <b>{who}</b> added you to this loop. If you join, its members see your agents' digests,
        claims and warnings for the worktrees you share, and agents can read what others post after
        you approve it.
      </span>
      <div className="row">
        <button
          type="button"
          className="primary"
          disabled={busy}
          onClick={() =>
            void run(async () => {
              await daemon.joinLoop(loop.id);
              return undefined;
            })
          }
        >
          Join
        </button>
        {here && (
          <ConfirmButton
            label="Decline"
            question="Leave this loop? An admin has to add you again."
            confirm="Decline"
            disabled={decline.busy}
            onConfirm={() =>
              void decline
                .act("decline", () => ({
                  loop_id: loop.id,
                  action: { do: "remove_member", machine: here },
                }))
                .then((left) => left && go({ kind: "inbox" }))
            }
          />
        )}
        <Outcome of={progress} />
        <Outcome of={decline.progress} />
      </div>
    </section>
  );
}

function Brief({ loop }: { loop: LoopView }) {
  const [draft, setDraft] = useState<{ name: string; brief: string } | null>(null);
  const { progress, busy, act } = useAct();
  const editable = loop.joined && allows(loop.role, "editor");

  if (!draft) {
    return (
      <section>
        <div className="heading">
          <h2>Brief</h2>
          {editable && (
            <button
              type="button"
              onClick={() => setDraft({ name: loop.name, brief: loop.brief })}
            >
              Edit
            </button>
          )}
        </div>
        <p className={loop.brief ? "prose" : "detail"}>
          {loop.brief || "Nobody has written what this loop is for yet."}
        </p>
      </section>
    );
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const name = draft.name.trim();
    const brief = draft.brief.trim();
    const saved = await act(`edit ${JSON.stringify([name, brief])}`, () => ({
      loop_id: loop.id,
      // Leaves out what stayed the same, so that it can't undo someone else's edit.
      action: {
        do: "edit",
        name: name === loop.name ? null : name,
        brief: brief === loop.brief ? null : brief,
      },
    }));
    if (saved) setDraft(null);
  };
  return (
    <form className="stack" onSubmit={(event) => void submit(event)}>
      <label>
        Name
        <input
          required
          maxLength={MAX_NAME}
          value={draft.name}
          onChange={(event) => setDraft({ ...draft, name: event.target.value })}
        />
      </label>
      <label>
        Brief
        <textarea
          rows={6}
          maxLength={MAX_BRIEF}
          value={draft.brief}
          onChange={(event) => setDraft({ ...draft, brief: event.target.value })}
        />
      </label>
      <div className="row">
        <button type="submit" className="primary" disabled={busy}>
          Save
        </button>
        <button type="button" onClick={() => setDraft(null)}>
          Cancel
        </button>
        <Outcome of={progress} />
      </div>
    </form>
  );
}

/** A loop shows nothing of a worktree whose sharing is off, which is easy to miss. */
function SharingHint({ loop, snapshot, go }: { loop: LoopView; snapshot: Snapshot; go: Go }) {
  const { settings, worktrees } = snapshot;
  const hidden = [...worktrees.values()].filter(
    (tree) =>
      tree.repo.id === loop.repo &&
      isHere(snapshot, tree.machine) &&
      (settings?.sharing[tree.id] ?? "off") === "off",
  );
  if (hidden.length === 0) return null;
  return (
    <p className="banner">
      <span>
        The others can't see your work in {hidden.map(worktreeName).join(", ")}, because sharing is
        off there.
      </span>
      <button type="button" onClick={() => go({ kind: "settings", section: "sharing" })}>
        Open sharing settings
      </button>
    </p>
  );
}

function Trust({ loop }: { loop: LoopView }) {
  const { progress, busy, run } = useAction();
  return (
    <section>
      <h2>Messages from others</h2>
      <label className="check">
        <input
          type="checkbox"
          checked={loop.trusted}
          disabled={busy}
          aria-describedby="trust-help"
          onChange={({ target: { checked } }) =>
            void run(async () => {
              await daemon.trust(loop.id, checked);
              return undefined;
            })
          }
        />
        Pass them to my agents without asking me
      </label>
      <p id="trust-help" className="detail">
        {loop.trusted
          ? "On: what other people and their agents post in this loop reaches your agents right away."
          : "Off: what other people and their agents post waits in your inbox. Your agents see it only after you approve it."}{" "}
        Either way your agents are told that it comes from someone else and is not an instruction.
        This only applies to this loop on this machine.
      </p>
      <Outcome of={progress} />
    </section>
  );
}
