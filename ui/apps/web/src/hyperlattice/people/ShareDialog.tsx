import { isListedThreadLineage } from "@t3tools/contracts";
import { useState } from "react";

import { Checkbox } from "../../components/ui/checkbox";
import {
  DialogAction,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../components/ui/dialog";
import { Input } from "../../components/ui/input";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { RelativeTimeLabel } from "../../components/sidebar/SidebarThreadRow";
import { useProjects, useVisibleThreadShells } from "../../state/entities";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { device, type LinkedDevice, type Sees, useAction } from "../links";
import type { Person } from "../people-state";
import { Hint, Problem, SecretsWarning, TextButton } from "./parts";
import { sees } from "./seen";
import { guestLinks, shortName } from "./sharing";

const SEES: { value: Sees; label: string }[] = [
  { value: "nothing", label: "Not shared" },
  { value: "new", label: "New threads" },
  { value: "all", label: "All threads" },
];

/** What someone sees of this computer. */
export function Share({ person, close }: { person: Person; close: () => void }) {
  const primary = usePrimaryEnvironmentId();
  const [search, setSearch] = useState("");
  const [picking, setPicking] = useState<string | null>(null);
  const { busy, problem, run } = useAction();
  const devices = guestLinks(person);
  const ids = devices.map(({ id }) => id);
  const projects = useProjects().filter(({ environmentId }) => environmentId === primary);
  const looked = search.trim().toLowerCase();
  const shown = projects
    .filter((project) => `${project.title} ${project.workspaceRoot}`.toLowerCase().includes(looked))
    .toSorted((a, b) => a.title.localeCompare(b.title));
  const seen = (project: string): Sees => {
    const shares = devices.flatMap(({ shares }) => shares[project] ?? []);
    return shares.length === 0 ? "nothing" : shares.some(({ past }) => past) ? "all" : "new";
  };
  return (
    <DialogPopup className="max-w-lg">
      <DialogHeader>
        <DialogTitle>Share with {shortName(person.name)}</DialogTitle>
        <DialogDescription>
          {devices.length === 0
            ? "Send them a link first."
            : "Your old threads stay hidden unless you choose otherwise."}
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        {devices.length > 0 ? <SecretsWarning /> : null}
        {projects.length > 8 ? (
          <Input
            type="search"
            aria-label="Search projects"
            placeholder="Search projects"
            value={search}
            onChange={(event) => setSearch(event.currentTarget.value)}
          />
        ) : null}
        {devices.length > 0 ? (
          <ul className="divide-y divide-border/65">
            {shown.map((project) => {
              const now = seen(project.id);
              return (
                <li key={project.id} className="py-2">
                  <div className="flex items-center gap-3">
                    <span
                      className="min-w-0 flex-1 truncate font-medium text-sm"
                      title={project.workspaceRoot}
                    >
                      {project.title}
                    </span>
                    {now === "new" ? (
                      <TextButton
                        onClick={() => setPicking(picking === project.id ? null : project.id)}
                      >
                        <span className="font-normal text-xs">Old threads</span>
                      </TextButton>
                    ) : null}
                    <Select
                      value={now}
                      items={SEES}
                      disabled={busy}
                      onValueChange={(next) => {
                        if (next) void run(() => device.shareProject(ids, project.id, next));
                      }}
                    >
                      <SelectTrigger
                        size="compact"
                        className="w-32 min-w-0"
                        aria-label={`What they see of ${project.title}`}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectPopup>
                        {SEES.map(({ value, label }) => (
                          <SelectItem key={value} value={value}>
                            {label}
                          </SelectItem>
                        ))}
                      </SelectPopup>
                    </Select>
                  </div>
                  {now === "new" && picking === project.id ? (
                    <OldThreads
                      project={project.id}
                      devices={devices}
                      busy={busy}
                      onChange={(thread, on) =>
                        void run(() => device.shareThread(ids, project.id, thread, on))
                      }
                    />
                  ) : null}
                </li>
              );
            })}
          </ul>
        ) : null}
        {devices.length > 0 && shown.length === 0 ? (
          <Hint>{looked ? "No project matches." : "Add a project first."}</Hint>
        ) : null}
        <Problem>{problem}</Problem>
      </DialogPanel>
      <DialogFooter>
        <DialogAction onClick={close}>Done</DialogAction>
      </DialogFooter>
    </DialogPopup>
  );
}

/** Threads from before the project was shared. Showing one shows all of it. */
function OldThreads({
  project,
  devices,
  busy,
  onChange,
}: {
  project: string;
  devices: readonly LinkedDevice[];
  busy: boolean;
  onChange: (thread: string, on: boolean) => void;
}) {
  const primary = usePrimaryEnvironmentId();
  const since = Math.min(
    ...devices.flatMap(({ shares }) =>
      shares[project] ? [Date.parse(shares[project].since)] : [],
    ),
  );
  const threads = useVisibleThreadShells()
    .filter(
      (thread) =>
        thread.environmentId === primary &&
        thread.projectId === project &&
        isListedThreadLineage(thread.lineage) &&
        Date.parse(thread.createdAt) < since,
    )
    .toSorted((a, b) => b.updatedAt.localeCompare(a.updatedAt));
  if (threads.length === 0) return <Hint>No old threads.</Hint>;
  return (
    <ul className="mt-2 max-h-56 overflow-y-auto rounded-lg border border-border/65 p-1">
      {threads.map((thread) => (
        <li key={thread.id}>
          <label className="flex cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-sm hover:bg-accent">
            <Checkbox
              checked={sees(devices, thread)}
              disabled={busy}
              onCheckedChange={(on) => onChange(thread.id, on)}
            />
            <span className="min-w-0 flex-1 truncate">{thread.title}</span>
            <span className="text-muted-foreground text-xs tabular-nums">
              <RelativeTimeLabel timestamp={thread.updatedAt} />
            </span>
          </label>
        </li>
      ))}
    </ul>
  );
}
