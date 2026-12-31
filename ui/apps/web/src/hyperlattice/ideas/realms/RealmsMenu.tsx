import { ChevronDownIcon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import { Popover, PopoverPopup, PopoverTrigger } from "../../../components/ui/popover";
import { cn } from "../../../lib/utils";
import { labelProjects, type ProjectDetails } from "../folders/projectLabels";
import { projectKey } from "../persist";
import {
  assignProjects,
  type RealmAssignment,
  undoAssignment,
  createRealm,
  deleteRealm,
  isDefaultRealm,
  renameRealm,
  setSelectedRealm,
  type Realm,
} from "./realms";
import { type RealmProject, useRealms } from "./useRealmFilter";

const selectClass = "h-7 w-full truncate rounded-md border border-border bg-popover px-1 text-xs";

export function RealmsMenu({
  projects,
  projectKey: currentKey,
  className,
}: {
  projects?: readonly (RealmProject & {
    displayName?: string;
    title?: string;
    environmentLabel?: string;
    workspaceRoot?: string;
  })[];
  projectKey?: string;
  className?: string;
}) {
  const { realms, selectedRealmId, projectRealm } = useRealms();
  const [draft, setDraft] = useState("");
  const [last, setLast] = useState<RealmAssignment | null>(null);
  const current = realms.find(({ id }) => id === selectedRealmId);
  const label = current?.name ?? "All projects";
  const fallbackKey = projects ? undefined : currentKey;
  const names = useMemo(() => {
    const entries = new Map<string, ProjectDetails>();
    for (const project of projects ?? []) {
      const id = project.projectId ?? project.id;
      if (!id) continue;
      const key = projectKey(project.environmentId, id);
      entries.set(key, {
        key,
        name: project.displayName ?? project.title ?? key,
        environmentLabel: project.environmentLabel ?? "",
        workspaceRoot: project.workspaceRoot ?? "",
      });
    }
    if (fallbackKey) {
      entries.set(fallbackKey, {
        key: fallbackKey,
        name: "Current project",
        environmentLabel: "",
        workspaceRoot: "",
      });
    }
    return entries;
  }, [projects, fallbackKey]);
  const counts = useMemo(() => {
    const totals = new Map<string, number>();
    for (const key of names.keys()) {
      const id = projectRealm[key] ?? "";
      totals.set(id, (totals.get(id) ?? 0) + 1);
    }
    return totals;
  }, [names, projectRealm]);

  return (
    <Popover>
      <PopoverTrigger
        render={
          <Button
            type="button"
            variant="ghost"
            size="compact"
            className={cn("max-w-full justify-between font-medium", className)}
            aria-label={`Realm: ${label}`}
          />
        }
      >
        <span className="min-w-0 truncate">{label}</span>
        <ChevronDownIcon aria-hidden className="size-3.5 opacity-70" />
      </PopoverTrigger>
      <PopoverPopup align="start" width="sm" padding="compact" aria-label="Manage realms">
        <div className="flex flex-col gap-2 text-xs">
          <label>
            Show projects in
            <select
              className={selectClass}
              value={selectedRealmId ?? ""}
              onChange={(event) => setSelectedRealm(event.target.value || null)}
            >
              <option value="">All projects ({names.size})</option>
              {realms.map((realm) => (
                <option key={realm.id} value={realm.id}>
                  {realm.name} ({counts.get(realm.id) ?? 0})
                </option>
              ))}
            </select>
          </label>
          {names.size > 0 ? (
            <ProjectPicker
              key={selectedRealmId ?? ""}
              names={names}
              counts={counts}
              currentKey={currentKey}
              onAssign={setLast}
            />
          ) : null}
          {last && last.after === projectRealm ? (
            <div role="status" className="flex items-center justify-between">
              Updated {last.count} {last.count === 1 ? "project" : "projects"}
              <Button
                size="compact"
                variant="ghost"
                onClick={() => {
                  undoAssignment(last);
                  setLast(null);
                }}
              >
                Undo
              </Button>
            </div>
          ) : null}
          <form
            className="flex items-center gap-1"
            onSubmit={(event) => {
              event.preventDefault();
              if (createRealm(draft)) setDraft("");
            }}
          >
            <Input
              size="compact"
              value={draft}
              placeholder="New realm"
              aria-label="New realm"
              onChange={(event) => setDraft(event.currentTarget.value)}
            />
            <Button type="submit" size="compact" variant="ghost" disabled={!draft.trim()}>
              Add
            </Button>
          </form>
          {current ? <RealmEditor key={current.id} realm={current} /> : null}
        </div>
      </PopoverPopup>
    </Popover>
  );
}

const PAGE_SIZE = 25;
type CandidateScope = "current" | "unassigned" | "all";

function ProjectPicker({
  names,
  counts,
  currentKey,
  onAssign,
}: {
  names: ReadonlyMap<string, ProjectDetails>;
  counts: ReadonlyMap<string, number>;
  currentKey: string | undefined;
  onAssign: (assignment: RealmAssignment) => void;
}) {
  const { projectRealm, selectedRealmId, realms } = useRealms();
  const [source, setSource] = useState<CandidateScope>(selectedRealmId ? "current" : "all");
  const [query, setQuery] = useState("");
  const [page, setPage] = useState(0);
  const [checked, setChecked] = useState(new Set<string>());
  const [target, setDestination] = useState<string | null>(null);
  const realmNames = useMemo(() => new Map(realms.map((r) => [r.id, r.name])), [realms]);
  const destination = target && !realmNames.has(target) ? null : target;
  const scope = useMemo(() => {
    const rows = [];
    for (const [key, project] of names) {
      const id = projectRealm[key];
      if (source === "current" && id !== selectedRealmId) continue;
      if (source === "unassigned" && id) continue;
      rows.push({ ...project, id });
    }
    return labelProjects(rows);
  }, [names, projectRealm, selectedRealmId, source]);
  const term = query.trim().toLowerCase();
  const results = useMemo(
    () =>
      term
        ? scope.filter((row) => row.search.includes(term) || row.key.toLowerCase().includes(term))
        : scope,
    [scope, term],
  );
  const index = Math.min(page, Math.max(0, Math.ceil(results.length / PAGE_SIZE) - 1));
  const start = index * PAGE_SIZE;
  const rows = useMemo(() => results.slice(start, start + PAGE_SIZE), [results, start]);
  const selected = useMemo(() => rows.filter(({ key }) => checked.has(key)), [rows, checked]);
  useEffect(() => {
    if (selected.length !== checked.size) setChecked(new Set(selected.map((row) => row.key)));
  }, [checked.size, selected]);
  useEffect(() => {
    if (target !== destination) setDestination(null);
  }, [target, destination]);
  const changes = destination === null ? [] : selected.filter(({ id }) => (id ?? "") !== destination);

  function showPage(next: number) {
    setPage(next);
    setChecked(new Set());
  }

  return (
    <fieldset className="flex min-w-0 flex-col gap-1">
      <legend>Assign projects</legend>
      <label>
        Choose projects from
        <select
          className={selectClass}
          value={source}
          onChange={(event) => {
            const next = event.currentTarget.value as CandidateScope;
            setSource(next);
            setDestination(next === "current" ? null : selectedRealmId);
            showPage(0);
          }}
        >
          {selectedRealmId ? (
            <option value="current">Current realm ({counts.get(selectedRealmId) ?? 0})</option>
          ) : null}
          <option value="unassigned">Unassigned ({counts.get("") ?? 0})</option>
          <option value="all">All permitted projects ({names.size})</option>
        </select>
      </label>
      <Input
        type="search"
        size="compact"
        placeholder="Search projects"
        aria-label="Search projects"
        value={query}
        onChange={(event) => {
          setQuery(event.currentTarget.value);
          showPage(0);
        }}
      />
      <div className="flex items-center justify-between">
        <span role="status">
          {rows.length
            ? `${start + 1} to ${start + rows.length} of ${results.length}`
            : "No matches"}
        </span>
        {results.length > PAGE_SIZE ? (
          <div className="flex gap-1">
            <Button
              size="compact"
              variant="ghost"
              disabled={!index}
              onClick={() => showPage(index - 1)}
            >
              Previous
            </Button>
            <Button
              size="compact"
              variant="ghost"
              disabled={start + PAGE_SIZE >= results.length}
              onClick={() => showPage(index + 1)}
            >
              Next
            </Button>
          </div>
        ) : null}
      </div>
      {rows.length > 0 ? (
        <>
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={selected.length === rows.length}
              onChange={(event) =>
                setChecked(new Set(event.target.checked ? rows.map((r) => r.key) : []))
              }
            />
            Select page ({rows.length}) - {selected.length} selected
          </label>
          <div key={source + ":" + term + ":" + index} className="max-h-32 overflow-y-auto">
            {rows.map(({ key, name, id, context, label }) => (
              <label key={key} className="flex min-h-6 items-center gap-2" title={label}>
                <input
                  type="checkbox"
                  checked={checked.has(key)}
                  onChange={(event) => {
                    const next = new Set(checked);
                    if (event.target.checked) next.add(key);
                    else next.delete(key);
                    setChecked(next);
                  }}
                />
                <span className="min-w-0 flex-1">
                  <span className="block truncate">{name}</span>
                  {context ? (
                    <span className="block truncate text-2xs text-muted-foreground">{context}</span>
                  ) : null}
                </span>
                {key === currentKey ? <span>Current</span> : null}
                <span className="max-w-1/3 truncate text-muted-foreground">
                  {id ? realmNames.get(id) : "No realm"}
                </span>
              </label>
            ))}
          </div>
          <div className="flex items-center gap-1">
            <select
              className={cn(selectClass, "min-w-0")}
              aria-label="Assigned realm"
              value={destination === null ? "" : "realm:" + destination}
              onChange={(event) => setDestination(event.target.value.slice("realm:".length))}
            >
              <option value="" disabled>
                Choose realm
              </option>
              <option value="realm:">No realm</option>
              {realms.map(({ id, name }) => (
                <option key={id} value={"realm:" + id}>
                  {name}
                </option>
              ))}
            </select>
            <Button
              size="compact"
              disabled={destination === null || !changes.length}
              onClick={() => {
                if (destination === null) return;
                const result = assignProjects(changes.map((row) => row.key), destination || null);
                if (result) {
                  setChecked(new Set());
                  onAssign(result);
                }
              }}
            >
              {destination === "" ? "Unassign" : "Assign"} {changes.length}
            </Button>
          </div>
        </>
      ) : null}
    </fieldset>
  );
}

function RealmEditor({ realm }: { realm: Realm }) {
  const [name, setName] = useState(realm.name);
  const [confirm, setConfirm] = useState(false);
  return (
    <div className="border-t border-border pt-2">
      {confirm ? (
        <p role="status" className="break-words">
          Delete {realm.name}? Its projects will become unassigned.
        </p>
      ) : (
        <form
          className="flex items-center gap-1"
          onSubmit={(event) => {
            event.preventDefault();
            if (renameRealm(realm.id, name)) setName(name.trim());
          }}
        >
          <Input
            size="compact"
            value={name}
            aria-label="Realm name"
            onChange={(event) => setName(event.currentTarget.value)}
          />
          <Button
            type="submit"
            size="compact"
            variant="ghost"
            disabled={!name.trim() || name.trim() === realm.name}
          >
            Rename
          </Button>
        </form>
      )}
      {!isDefaultRealm(realm.id) ? (
        <div className="mt-1 flex justify-end gap-1">
          {confirm ? (
            <Button size="compact" variant="ghost" onClick={() => setConfirm(false)}>
              Cancel
            </Button>
          ) : null}
          <Button
            size="compact"
            variant="ghost"
            className="text-destructive"
            onClick={() => {
              if (confirm) deleteRealm(realm.id);
              else setConfirm(true);
            }}
          >
            {confirm ? "Confirm deletion" : "Delete realm"}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
