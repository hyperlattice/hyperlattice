import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import type { EnvironmentId } from "@t3tools/contracts";
import {
  EllipsisIcon,
  FolderOpenIcon,
  LaptopIcon,
  MessageCircleIcon,
  MonitorIcon,
} from "lucide-react";

import { ProviderInstanceIcon } from "../../components/chat/ProviderInstanceIcon";
import { cn } from "../../lib/utils";
import type { Device, Person } from "../people-state";
import { blocked, mayAddProjects, type Project, projectsOn } from "./menus";
import { guestLinks, shortName } from "./sharing";
import { menuHandlers, type ShowMenu } from "./Tile";

/** Someone's devices, below their tile. Choosing one starts a thread there. */
export function Devices({
  id,
  person,
  projects,
  active,
  only,
  sameName,
  onMessage,
  onShare,
  onStart,
  onMenu,
  onShowEveryone,
}: {
  id: string;
  person: Person;
  projects: readonly Project[];
  /** The device of the thread on screen. */
  active: EnvironmentId | null;
  /** The thread list is down to this person. */
  only: boolean;
  /** Someone else goes by the same name. */
  sameName: boolean;
  onMessage: () => void;
  onShare: () => void;
  /** No project: this device has none yet. */
  onStart: (project: Project | undefined) => void;
  onMenu: (device: Device) => ShowMenu;
  onShowEveryone: () => void;
}) {
  return (
    <div
      id={id}
      className="col-span-full grid grid-rows-[1fr] transition-[grid-template-rows,opacity] duration-200 ease-out motion-reduce:transition-none starting:grid-rows-[0fr] starting:opacity-0"
    >
      <div className="min-h-0 overflow-hidden rounded-xl bg-sidebar-control-surface">
        <ul
          aria-label={person.you ? "Your devices" : `${person.name}'s devices`}
          className="flex flex-col gap-px p-1"
        >
          {person.you ? null : (
            <li>
              <button
                type="button"
                onClick={onMessage}
                className="flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left font-medium text-sidebar-foreground text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
              >
                <MessageCircleIcon className="size-4 shrink-0 text-(--sidebar-icon-color)" />
                <span className="truncate">Message {shortName(person.name)}</span>
              </button>
            </li>
          )}
          {guestLinks(person).length > 0 ? (
            <li>
              <button
                type="button"
                onClick={onShare}
                aria-label={`Share projects with ${shortName(person.name)}`}
                className="flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left font-medium text-sidebar-foreground text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
              >
                <FolderOpenIcon className="size-4 shrink-0 text-(--sidebar-icon-color)" />
                <span className="truncate">Share projects</span>
              </button>
            </li>
          ) : null}
          {sameName ? (
            <li className="px-2 py-1 text-sidebar-muted-foreground text-xs">
              Someone else is also called {person.name.trim()}. It may be their other device, or
              another person. What you share with one doesn't reach the other.
            </li>
          ) : null}
          {person.devices.map((device) => (
            <DeviceRow
              key={device.key}
              device={device}
              projects={projects}
              active={active !== null && active === device.environment}
              onStart={onStart}
              onMenu={onMenu(device)}
            />
          ))}
        </ul>
        {only ? (
          <p className="mx-1 flex items-center gap-2 border-sidebar-border border-t py-1.5 ps-2 pe-1 text-sidebar-muted-foreground text-xs">
            <span className="min-w-0 flex-1 truncate">
              Only {person.you ? "your" : `${shortName(person.name)}'s`} threads
            </span>
            <button
              type="button"
              onClick={onShowEveryone}
              className="shrink-0 cursor-pointer rounded-sm px-1 font-medium text-sidebar-foreground outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
            >
              Show all
            </button>
          </p>
        ) : null}
      </div>
    </div>
  );
}

function DeviceRow({
  device,
  projects,
  active,
  onStart,
  onMenu,
}: {
  device: Device;
  projects: readonly Project[];
  active: boolean;
  onStart: (project: Project | undefined) => void;
  onMenu: ShowMenu;
}) {
  const { name, here, online, link, agents, problem, working } = device;
  const own = projectsOn(device, projects);
  const latest = own[0];
  const reason = blocked(device, projects);
  const Icon = /book|laptop|air\b/i.test(name) ? LaptopIcon : MonitorIcon;

  let detail: string;
  if (link?.gets === "none") detail = "Opens your shared projects";
  else if (reason === "Can't connect") detail = problem ?? reason;
  else {
    detail = [
      working.length > 0 ? `${working.length} working` : null,
      here ? "This computer" : null,
      reason,
      reason === null && !latest && mayAddProjects(device) ? "Add a project" : null,
      ...own.map(({ title }) => title),
    ]
      .filter((part) => part !== null)
      .join(" · ");
  }
  const hint =
    reason === null
      ? latest
        ? `New thread in ${latest.title} on ${name}`
        : `Add a project on ${name}`
      : detail;
  const usable = link?.gets === "guest" ? (agents ?? []) : [];

  return (
    <li className="group/device relative flex items-center">
      <button
        type="button"
        // Not `disabled`: its menu still has to open.
        aria-disabled={reason !== null}
        title={hint}
        onClick={() => reason === null && onStart(latest)}
        {...menuHandlers(onMenu)}
        className={cn(
          "flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2 py-1.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
          reason === null ? "cursor-pointer hover:bg-sidebar-row-hover" : "cursor-default",
          active && "bg-sidebar-row-active",
        )}
      >
        <Icon
          className={cn("size-4 shrink-0 text-(--sidebar-icon-color)", !online && "opacity-60")}
        />
        <span className={cn("min-w-0 flex-1", !online && "opacity-60")}>
          <span className="block truncate font-medium text-sidebar-foreground text-sm">{name}</span>
          <span className="block truncate text-sidebar-muted-foreground text-xs">{detail}</span>
        </span>
        {/* Gives way to the menu button. */}
        <span className="flex min-w-5 shrink-0 items-center justify-end gap-1 group-focus-within/device:invisible group-hover/device:invisible">
          {usable.slice(0, 3).map((agent) => (
            <ProviderInstanceIcon
              key={agent.instanceId}
              driverKind={agent.driver}
              displayName={resolveProviderInstanceDisplayName(agent)}
              size="compact"
            />
          ))}
          {usable.length > 0 ? (
            <span className="sr-only">
              You can use {usable.map(resolveProviderInstanceDisplayName).join(", ")}
            </span>
          ) : null}
        </span>
      </button>
      <button
        type="button"
        aria-haspopup="menu"
        aria-label={`Options for ${name}`}
        onClick={(event) => {
          const { left, bottom } = event.currentTarget.getBoundingClientRect();
          onMenu({ x: left, y: bottom + 4 }, event.detail === 0 ? "keyboard" : "mouse");
        }}
        {...menuHandlers(onMenu)}
        className="absolute right-1.5 flex size-6 cursor-pointer items-center justify-center rounded-md text-sidebar-muted-foreground opacity-0 outline-none hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-ring group-focus-within/device:opacity-100 group-hover/device:opacity-100 aria-expanded:opacity-100 pointer-coarse:opacity-100"
      >
        <EllipsisIcon className="size-4" />
      </button>
    </li>
  );
}
