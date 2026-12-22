import { type FormEvent, useEffect, useState } from "react";
import { Connections } from "./Connections";
import { daemon, describe, type Snapshot } from "./daemon";
import { worktreeName } from "./format";
import type { Settings, Sharing } from "./protocol";

const SHARING_NAMES = {
  off: "Not shared",
  loop: "People in a loop",
  org: "All paired machines and organization members",
} satisfies Record<Sharing, string>;

const SHARING_LEVELS = ["off", "loop", "org"] as const;

function isSharing(value: string): value is Sharing {
  return Object.hasOwn(SHARING_NAMES, value);
}

type Draft = {
  person: string;
  budget: number;
  changelogs: boolean;
  name: string;
  deny: string;
  sharing: Record<string, Sharing>;
};

function draftOf(settings: Settings): Draft {
  return {
    person: settings.person ?? "",
    budget: settings.search_budget,
    changelogs: settings.changelogs,
    name: settings.machine_name ?? "",
    deny: settings.deny.join("\n"),
    sharing: settings.sharing,
  };
}

function apply(settings: Settings, draft: Draft): Settings {
  return {
    ...settings,
    person: draft.person.trim() || null,
    search_budget: draft.budget,
    changelogs: draft.changelogs,
    machine_name: draft.name.trim() || null,
    deny: draft.deny
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line !== ""),
    sharing: Object.fromEntries(
      Object.entries(draft.sharing).filter(([, level]) => level !== "off"),
    ),
  };
}

export function SettingsPage({
  snapshot,
  settings,
  section,
  now,
}: {
  snapshot: Snapshot;
  settings: Settings;
  section: "machines" | "sharing" | null;
  now: number;
}) {
  useEffect(() => {
    if (section) document.getElementById(section)?.scrollIntoView();
  }, [section]);
  const { status, worktrees } = snapshot;
  const [draft, setDraft] = useState(() => draftOf(settings));
  const [result, setResult] = useState<string | null>(null);

  const save = async (next: Settings, message: string) => {
    try {
      await daemon.saveSettings(next);
      setResult(message);
    } catch (error) {
      setResult(describe(error));
    }
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    void save(apply(settings, draft), "Saved.");
  };

  return (
    <form className="settings" onSubmit={submit}>
      <h1>Settings</h1>
      <Connections snapshot={snapshot} now={now} />
      <section className="stack">
        <label>
          Display name
          <input
            value={draft.person}
            onChange={(e) => setDraft({ ...draft, person: e.target.value })}
          />
        </label>
        <label>
          Monthly Exa searches per loop
          <input
            type="number"
            required
            min={0}
            value={draft.budget}
            onChange={(e) => setDraft({ ...draft, budget: Number(e.target.value) })}
          />
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={draft.changelogs}
            onChange={(e) => setDraft({ ...draft, changelogs: e.target.checked })}
          />{" "}
          Check dependency changelogs with Exa
        </label>
      </section>

      <section>
        <h2>Recording</h2>
        <p>
          {settings.paused
            ? "Paused. Changes made now are never recorded."
            : "On. File changes in your agents' repositories are recorded on this machine."}
        </p>
        <button
          type="button"
          onClick={() =>
            void save(
              { ...settings, paused: !settings.paused },
              settings.paused ? "Recording again." : "Paused.",
            )
          }
        >
          {settings.paused ? "Resume recording" : "Pause recording"}
        </button>
      </section>

      <section>
        <h2>
          <label htmlFor="machine-name">Machine name</label>
        </h2>
        <input
          id="machine-name"
          value={draft.name}
          placeholder={status?.machine.name}
          onChange={(event) => setDraft({ ...draft, name: event.target.value })}
        />
      </section>

      <section>
        <h2>
          <label htmlFor="deny">Files to never record</label>
        </h2>
        <p id="deny-help">
          One pattern per line, written like .gitignore. Adding a pattern also deletes what was
          already recorded about those files. Files that Git ignores are never recorded.
        </p>
        <textarea
          id="deny"
          rows={5}
          spellCheck={false}
          aria-describedby="deny-help"
          placeholder="internal/"
          value={draft.deny}
          onChange={(event) => setDraft({ ...draft, deny: event.target.value })}
        />
        <details>
          <summary>Always excluded ({status?.built_in_deny.length ?? 0})</summary>
          <ul className="patterns">
            {status?.built_in_deny.map((pattern) => (
              <li key={pattern}>{pattern}</li>
            ))}
          </ul>
        </details>
      </section>

      <section>
        <h2 id="sharing">Sharing</h2>
        <p>
          Sharing lets others see file changes and agent activity. Turning it off stops future
          updates.
        </p>
        {worktrees.size === 0 && <p>Repositories appear here once an agent works in one.</p>}
        <ul className="sharing">
          {[...worktrees.values()]
            .filter((tree) => tree.machine === status?.machine.id)
            .map((tree) => (
              <li key={tree.id}>
                <label htmlFor={tree.id}>
                  {worktreeName(tree)}
                  <span className="detail">{tree.path}</span>
                </label>
                <select
                  id={tree.id}
                  value={draft.sharing[tree.id] ?? "off"}
                  onChange={({ target: { value } }) => {
                    if (!isSharing(value)) return;
                    setDraft({ ...draft, sharing: { ...draft.sharing, [tree.id]: value } });
                  }}
                >
                  {SHARING_LEVELS.map((level) => (
                    <option key={level} value={level}>
                      {SHARING_NAMES[level]}
                    </option>
                  ))}
                </select>
              </li>
            ))}
        </ul>
      </section>

      <footer>
        <button type="submit" className="primary">
          Save
        </button>
        <span role="status">{result}</span>
      </footer>
    </form>
  );
}
