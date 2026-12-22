import { useState } from "react";
import * as v from "valibot";
import { Outcome, useAct } from "./actions";
import type { Snapshot } from "./daemon";
import type { Go } from "./links";
import { LoopId } from "./protocol";
import { MAX_NAME, MAX_BRIEF } from "./LoopPage";
import { isHere } from "./people";

export function NewLoopPage({ snapshot, go }: { snapshot: Snapshot; go: Go }) {
  const repos = new Map(
    [...snapshot.worktrees.values()]
      .filter((tree) => isHere(snapshot, tree.machine))
      .map(({ repo }) => [repo.id, repo]),
  );
  const [selected, select] = useState("");
  const repo = [...repos.values()].find((r) => r.id === selected) ?? [...repos.values()][0];
  const [name, setName] = useState("");
  const [brief, setBrief] = useState("");
  const [id] = useState(() => v.parse(LoopId, crypto.randomUUID()));
  const { act, progress, busy } = useAct();
  return (
    <div className="page">
      <h1>New loop</h1>
      {repo ? (
        <form
          className="stack narrow"
          onSubmit={(event) => {
            event.preventDefault();
            void act(JSON.stringify([repo.id, name, brief]), () => ({
              loop_id: id,
              action: { do: "create", repo: repo.id, name: name.trim(), brief: brief.trim() },
            })).then((ok) => ok && go({ kind: "loop", loop: id }));
          }}
        >
          <label>
            Repository
            <select value={repo.id} onChange={(e) => select(e.target.value)}>
              {[...repos.values()].map((r) => (
                <option key={r.id} value={r.id}>
                  {r.name}
                </option>
              ))}
            </select>
          </label>
          <label>
            Name
            <input
              required
              maxLength={MAX_NAME}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <label>
            Brief
            <textarea
              rows={6}
              maxLength={MAX_BRIEF}
              value={brief}
              onChange={(e) => setBrief(e.target.value)}
              placeholder="What should the agents coordinate on?"
            />
          </label>
          <p className="detail">
            Add people after creating the loop. You control file sharing in Settings.
          </p>
          <div className="row">
            <button className="primary" disabled={busy || !name.trim()}>
              Create loop
            </button>
            <Outcome of={progress} />
          </div>
        </form>
      ) : (
        <p>Start an agent in a Git repository to create your first loop.</p>
      )}
    </div>
  );
}
