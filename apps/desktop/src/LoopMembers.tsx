import { ConfirmButton, Outcome, useAct } from "./actions";
import type { Snapshot } from "./daemon";
import type { Go } from "./links";
import { ROLE_NAMES } from "./LoopPage";
import { isHere, personOf } from "./people";
import type { LoopView, Member, Role } from "./protocol";

export function LoopMembers({
  loop,
  snapshot,
  go,
}: {
  loop: LoopView;
  snapshot: Snapshot;
  go: Go;
}) {
  const { act, busy, progress } = useAct();
  const admin = loop.joined && loop.role === "admin";
  const available = [...snapshot.machines.values()].filter(
    (m) => !loop.members.some((member) => member.machine === m.id),
  );
  const set = (member: Member) =>
    void act(JSON.stringify(member), () => ({
      loop_id: loop.id,
      action: { do: "set_member", ...member },
    }));
  const roles: Role[] = ["viewer", "participant", "editor", "admin"];
  return (
    <section>
      <h2>Members</h2>
      {loop.members.map((m) => (
        <div className="row" key={m.machine}>
          <span className="name">{m.name}</span>
          {admin ? (
            <select
              aria-label={"Role for " + m.name}
              value={m.role}
              disabled={busy}
              onChange={(e) => {
                const role = roles.find((r) => r === e.target.value);
                if (role) set({ ...m, role });
              }}
            >
              {roles.map((r) => (
                <option key={r} value={r}>
                  {ROLE_NAMES[r]}
                </option>
              ))}
            </select>
          ) : (
            ROLE_NAMES[m.role]
          )}
          {loop.joined && (admin || isHere(snapshot, m.machine)) && (
            <ConfirmButton
              label={isHere(snapshot, m.machine) ? "Leave" : "Remove"}
              confirm="Remove"
              question={"Remove " + m.name + " from this loop?"}
              disabled={busy}
              onConfirm={() =>
                void act("remove " + m.machine, () => ({
                  loop_id: loop.id,
                  action: { do: "remove_member", machine: m.machine },
                }))
              }
            />
          )}
        </div>
      ))}
      {admin && (
        <div className="row">
          {available.map((m) => (
            <button
              key={m.id}
              disabled={busy}
              onClick={() => set({ machine: m.id, name: personOf(m), role: "participant" })}
            >
              Invite {personOf(m)} ({m.name})
            </button>
          ))}
          <button onClick={() => go({ kind: "settings", section: "machines" })}>
            Pair a machine
          </button>
        </div>
      )}
      <Outcome of={progress} />
    </section>
  );
}
