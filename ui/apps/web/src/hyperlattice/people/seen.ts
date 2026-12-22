import {
  type ContextMenuItem,
  type ScopedThreadRef,
  seesThread,
  type ShareableThread,
} from "@t3tools/contracts";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";

import { readPrimaryEnvironmentId } from "../../state/environments";
import { readThreadShell } from "../../state/entities";
import { device, type LinkedDevice, type Links, readLinks } from "../links";
import { shortName } from "./sharing";

/** Someone else who can open this computer, with all their devices. */
export type Guest = { id: string; name: string; devices: LinkedDevice[] };

export function guestsIn(links: Links | null): Guest[] {
  const guests = new Map<string, Guest>();
  for (const link of links?.devices ?? []) {
    if (link.gives !== "guest") continue;
    const { id, name } = link.person;
    const guest = guests.get(id) ?? { id, name, devices: [] };
    guest.devices.push(link);
    guests.set(id, guest);
  }
  return [...guests.values()];
}

const shareable = (
  thread: Pick<EnvironmentThreadShell, "id" | "projectId" | "createdAt" | "lineage">,
): ShareableThread => ({
  id: thread.id,
  project: thread.projectId,
  created: Date.parse(thread.createdAt),
  parent: thread.lineage.parentThreadId,
});

/** Whether any of these devices sees a thread of this computer. */
export const sees = (devices: readonly LinkedDevice[], thread: EnvironmentThreadShell) =>
  devices.some(({ shares }) =>
    seesThread(shares, shareable(thread), (id) => {
      const other = readThreadShell({
        environmentId: thread.environmentId,
        threadId: id as ScopedThreadRef["threadId"],
      });
      return other ? shareable(other) : undefined;
    }),
  );

/** Everyone else who sees a thread of this computer. */
export const viewersOf = (links: Links | null, thread: EnvironmentThreadShell) =>
  guestsIn(links).filter(({ devices }) => sees(devices, thread));

const PREFIX = "people:";

/** Who sees a thread, for its menu. Nothing while its project is shared with nobody. */
export function seenByMenu<T extends string>(ref: ScopedThreadRef): ContextMenuItem<T>[] {
  const thread = ref.environmentId === readPrimaryEnvironmentId() ? readThreadShell(ref) : null;
  if (!thread) return [];
  const guests = guestsIn(readLinks()).filter(({ devices }) =>
    devices.some(({ shares }) => Object.hasOwn(shares, thread.projectId)),
  );
  if (guests.length === 0) return [];
  const entry = (
    label: string,
    devices: readonly LinkedDevice[],
    on: boolean,
  ): ContextMenuItem<T> => ({
    id: (PREFIX +
      JSON.stringify({
        project: thread.projectId,
        thread: thread.id,
        on,
        devices: devices.map(({ id }) => id),
      })) as T,
    label,
  });
  const viewers = guests.filter(({ devices }) => sees(devices, thread));
  const everyone = guests.flatMap(({ devices }) => devices);
  return [
    {
      ...entry("Visible to", [], false),
      icon: "user-plus",
      separatorBefore: true,
      children: [
        { ...entry("Only me", everyone, false), checked: viewers.length === 0 },
        ...guests.map((guest, index) => {
          const on = viewers.includes(guest);
          return {
            ...entry(shortName(guest.name), guest.devices, !on),
            checked: on,
            separatorBefore: index === 0,
          };
        }),
      ],
    },
  ];
}

/** Carries out an entry of `seenByMenu`. `null` if it is another menu's. */
export function chooseSeenBy(id: string): Promise<unknown> | null {
  if (!id.startsWith(PREFIX)) return null;
  const { devices, project, thread, on } = JSON.parse(id.slice(PREFIX.length));
  return device.shareThread(devices, project, thread, on);
}
