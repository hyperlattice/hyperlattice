import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type {
  ContextMenuItem,
  EnvironmentId,
  ProjectId,
  ScopedProjectRef,
} from "@t3tools/contracts";

import type { Device, Person } from "../people-state";
import type { Opened } from "../PeopleDialogs";
import { guestLinks, shortName } from "./sharing";

export type Project = {
  environmentId: EnvironmentId;
  id: ProjectId;
  title: string;
  updatedAt: string;
};

/** What choosing an entry does. */
export type Choice =
  | { do: "start"; project: ScopedProjectRef }
  | { do: "add project" }
  | { do: "show only"; person: string }
  | { do: "show everyone" }
  | { do: "open"; opened: Opened }
  | { do: "pool" }
  | { do: "message"; person: string }
  | { do: "ask for past"; person: string }
  | { do: "pause"; paused: boolean }
  | { do: "copy"; text: string };

/** An entry without a choice is off, and its detail says why. */
export type Entry = {
  label: string;
  detail?: string;
  destructive?: boolean;
  /** Starts a new group. */
  apart?: boolean;
  choice: Choice | null;
  entries?: Entry[];
};

export const toItems = (entries: readonly Entry[]): ContextMenuItem<string>[] =>
  entries.map(({ label, detail, destructive, apart, choice, entries: children }) => ({
    id: JSON.stringify(choice),
    label,
    ...(detail ? { detail } : {}),
    ...(destructive ? { destructive } : {}),
    ...(apart ? { separatorBefore: true } : {}),
    ...(children ? { children: toItems(children) } : { disabled: choice === null }),
  }));

export const toChoice = (id: string) => JSON.parse(id) as Choice | null;

const open = (opened: Opened): Choice => ({ do: "open", opened });

export const projectsOn = (device: Device, projects: readonly Project[]) =>
  projects
    .filter(({ environmentId }) => environmentId === device.environment)
    .toSorted((a, b) => b.updatedAt.localeCompare(a.updatedAt));

/** Nobody adds projects on someone else's device. */
export const mayAddProjects = ({ link }: Device) => link === null || link.gets === "owner";

/** Why no thread can start on a device. `null` if one can. */
export function blocked(device: Device, projects: readonly Project[]): string | null {
  const { link, online, environment, agents, problem } = device;
  if (link?.gets === "none") return "You can't open it";
  if (link && !link.online) return "Offline";
  if (!online || environment === null) return problem === null ? "Connecting…" : "Can't connect";
  if (link?.gets === "guest" && agents?.length === 0) return "Watch only";
  if (!mayAddProjects(device) && projectsOn(device, projects).length === 0) {
    return "Nothing shared with you yet";
  }
  return null;
}

/** Entries for the projects of one device, newest first. */
function starts(device: Device, projects: readonly Project[]): Entry[] {
  const list = projectsOn(device, projects).map((project): Entry => ({
    label: project.title,
    choice: { do: "start", project: scopeProjectRef(project.environmentId, project.id) },
  }));
  return list.length === 0 ? [{ label: "Add a project…", choice: { do: "add project" } }] : list;
}

function newThread(devices: readonly Device[], projects: readonly Project[]): Entry | null {
  // A device that you can't open is no place for your threads, on or off.
  const reachable = devices.filter(({ link }) => link?.gets !== "none");
  const ready = reachable.filter((device) => blocked(device, projects) === null);
  const [first, second] = ready;
  if (!first) {
    const reason = reachable[0] && blocked(reachable[0], projects);
    return reason ? { label: "New thread", detail: reason, choice: null } : null;
  }
  if (second) {
    return {
      label: "New thread on",
      choice: null,
      entries: ready.map((device) => ({
        label: device.name,
        choice: null,
        entries: starts(device, projects),
      })),
    };
  }
  const entries = starts(first, projects);
  const [only] = entries;
  if (entries.length > 1 || !only) return { label: "New thread in", choice: null, entries };
  return only.choice?.do === "start"
    ? { label: "New thread", detail: only.label, choice: only.choice }
    : only;
}

const sharing = (paused: boolean): Entry => ({
  label: paused ? "Resume sharing" : "Pause sharing",
  choice: { do: "pause", paused: !paused },
});

const share = (person: Person): Entry => ({
  label: "Share projects…",
  choice: open({ kind: "share", person: person.key }),
});

const theirAi = (person: Person): Entry => ({
  label: "AI they can use…",
  choice: open({ kind: "ai", person: person.key }),
});

/** Someone whose link you accepted may have no way in here. That is fine, and can be changed. */
const letThemIn: Entry = {
  label: "Let them use this computer…",
  choice: open({ kind: "add" }),
};

export function personMenu(
  person: Person,
  {
    projects,
    paused,
    only,
    canFilter,
  }: {
    projects: readonly Project[];
    paused: boolean;
    /** The thread list is down to this person. */
    only: boolean;
    /** The thread list also has other people's threads. */
    canFilter: boolean;
  },
): Entry[] {
  const start = newThread(person.devices, projects);
  const filter: Entry | null = only
    ? { label: "Show everyone's threads", choice: { do: "show everyone" } }
    : canFilter
      ? {
          label: person.you ? "Show only your threads" : "Show only their threads",
          choice: { do: "show only", person: person.key },
        }
      : null;
  const use = [start, filter].filter((entry) => entry !== null);
  if (person.you) {
    return [
      ...use,
      { label: "Edit your profile…", apart: true, choice: open({ kind: "name" }) },
      { label: "Add a device…", choice: open({ kind: "add", gives: "owner" }) },
      { ...sharing(paused), apart: true },
    ];
  }
  const links = person.devices.flatMap(({ link }) => (link ? [link] : []));
  const sharingEntries =
    guestLinks(person).length > 0 ? [share(person), theirAi(person)] : [letThemIn];
  const visits = links.some(({ gets }) => gets === "guest");
  return [
    { label: "Message", choice: { do: "message", person: person.key } },
    ...use,
    ...(visits
      ? [
          {
            label: "Ask for earlier threads",
            choice: { do: "ask for past", person: person.key },
          } satisfies Entry,
        ]
      : []),
    ...sharingEntries.map((entry, index) => ({ ...entry, apart: index === 0 })),
    { label: "Copy name", apart: true, choice: { do: "copy", text: person.name } },
    {
      label: "Disconnect…",
      destructive: true,
      choice: open({ kind: "unlink", name: shortName(person.name), links }),
    },
  ];
}

export function deviceMenu(person: Person, device: Device, projects: readonly Project[]): Entry[] {
  const { link } = device;
  const start = newThread([device], projects);
  return [
    ...(start ? [start] : []),
    ...(link?.gives === "guest" ? [{ ...theirAi(person), apart: true }] : []),
    ...(link
      ? [
          {
            label: "Disconnect…",
            destructive: true,
            apart: link.gives !== "guest",
            choice: open({ kind: "unlink", name: device.name, links: [link] }),
          },
        ]
      : []),
  ];
}

export const sectionMenu = (paused: boolean): Entry[] => [
  { label: "Add people and devices…", choice: open({ kind: "add" }) },
  { label: "Shared skills and themes…", apart: true, choice: { do: "pool" } },
  { ...sharing(paused), apart: true },
];
