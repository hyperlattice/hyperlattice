import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ScopedProjectRef } from "@t3tools/contracts";
import { useRouter } from "@tanstack/react-router";
import {
  EllipsisIcon,
  FolderKeyIcon,
  LibraryIcon,
  LaptopIcon,
  MonitorIcon,
  PauseIcon,
  PlayIcon,
  PlusIcon,
  SquarePenIcon,
  UnplugIcon,
  UserPlusIcon,
} from "lucide-react";
import { lazy, Suspense, useEffect, useId, useState } from "react";

import { openCommandPalette } from "../commandPaletteBus";
import { SidebarHeaderIconButton } from "../components/sidebar/SidebarThreadHeader";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../components/ui/menu";
import { cn } from "../lib/utils";
import { useProjects } from "../state/entities";
import { Initial } from "./Initial";
import { device, useAction, useLinks } from "./links";
import { type Device, type Person, usePeople } from "./people-state";
import { type Opened, PeopleDialog } from "./PeopleDialogs";

const PoolDialog = lazy(async () => ({ default: (await import("./PoolDialog")).PoolDialog }));

const environmentsOf = (person: Person) =>
  person.devices.flatMap(({ environment }) => (environment === null ? [] : [environment]));

/** Who is here. Choosing a person shows their devices, and choosing one starts a thread on it. */
export function People({
  excluded,
  onFilter,
  onNewThread,
  active,
}: {
  /** The devices whose threads the list below leaves out. */
  excluded: ReadonlySet<EnvironmentId>;
  onFilter: (excluded: ReadonlySet<EnvironmentId>) => void;
  onNewThread: (project: ScopedProjectRef) => void;
  /** The device of the thread on screen. */
  active: EnvironmentId | null;
}) {
  const { links, problem: unreachable, invitation, destination } = useLinks();
  const { history } = useRouter();
  useEffect(() => {
    if (destination === null) return;
    device.arrive();
    history.push(destination);
  }, [destination, history]);
  const [picked, setPicked] = useState<string | null>(null);
  const [opened, setOpened] = useState<Opened | null>(null);
  const [poolOpen, setPoolOpen] = useState(false);
  const { problem, run } = useAction();
  const heading = useId();
  const people = usePeople();
  const everyone = people.flatMap(environmentsOf);
  if (!links) return null;

  // The list below shows only the chosen person's threads, so its filter also says who that is.
  const chosen =
    people.find(({ key }) => key === picked) ??
    people.find((person) => {
      const theirs = new Set(environmentsOf(person));
      return (
        theirs.size > 0 &&
        theirs.size < everyone.length &&
        everyone.every((id) => excluded.has(id) !== theirs.has(id))
      );
    });
  const choose = (person: Person) => {
    const theirs = new Set(person === chosen ? [] : environmentsOf(person));
    setPicked(person === chosen ? null : person.key);
    onFilter(new Set(theirs.size === 0 ? [] : everyone.filter((id) => !theirs.has(id))));
  };
  const close = () => {
    setOpened(null);
    device.dismissInvitation();
  };
  const trouble = problem ?? unreachable;

  return (
    <section aria-labelledby={heading} className="px-(--sidebar-content-inset) pt-1 pb-1">
      <div className="flex h-7 items-center ps-2">
        <h2
          id={heading}
          className="flex-1 select-none font-medium text-sidebar-muted-foreground text-xs"
        >
          People
        </h2>
        <SidebarHeaderIconButton label="Shared skills and themes" onClick={() => setPoolOpen(true)}>
          <LibraryIcon />
        </SidebarHeaderIconButton>
        <SidebarHeaderIconButton
          label="Add people and devices"
          onClick={() => setOpened({ kind: "add" })}
        >
          <PlusIcon />
        </SidebarHeaderIconButton>
        <Menu>
          <MenuTrigger
            render={
              <SidebarHeaderIconButton label="Sharing">
                <EllipsisIcon />
              </SidebarHeaderIconButton>
            }
          />
          <MenuPopup align="end" className="w-56">
            <MenuItem onClick={() => setOpened({ kind: "share" })}>
              <FolderKeyIcon />
              Choose shared projects…
            </MenuItem>
            <MenuItem onClick={() => void run(() => device.pause(!links.paused))}>
              {links.paused ? <PlayIcon /> : <PauseIcon />}
              {links.paused ? "Resume sharing" : "Pause sharing"}
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => setOpened({ kind: "add" })}>
              <UserPlusIcon />
              Add people and devices…
            </MenuItem>
          </MenuPopup>
        </Menu>
      </div>

      <div className="grid grid-flow-row-dense grid-cols-[repeat(auto-fill,minmax(3.5rem,1fr))] gap-x-1 gap-y-1 px-1">
        {people.map((person) => (
          <Tile
            key={person.key}
            person={person}
            chosen={person === chosen}
            quiet={chosen !== undefined && person !== chosen}
            onClick={() => choose(person)}
          />
        ))}
        {chosen ? (
          <div
            key={chosen.key}
            className="col-span-full grid grid-rows-[1fr] transition-[grid-template-rows,opacity] duration-200 ease-out motion-reduce:transition-none starting:grid-rows-[0fr] starting:opacity-0"
          >
            <ul className="mb-1 flex min-h-0 flex-col gap-px overflow-hidden rounded-xl bg-sidebar-control-surface p-1">
              {chosen.devices.map((entry) => (
                <DeviceRow
                  key={entry.key}
                  device={entry}
                  active={active !== null && active === entry.environment}
                  onNewThread={onNewThread}
                  open={setOpened}
                />
              ))}
            </ul>
          </div>
        ) : null}
        {people.length === 1 ? (
          <button
            type="button"
            onClick={() => setOpened({ kind: "add" })}
            className="group flex cursor-pointer flex-col items-center gap-1 rounded-xl p-1 text-sidebar-muted-foreground outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            <span className="flex aspect-square w-full max-w-14 items-center justify-center rounded-[28%] border-[1.5px] border-sidebar-muted-foreground/35 border-dashed group-hover:border-sidebar-muted-foreground/70">
              <UserPlusIcon className="size-4.5" />
            </span>
            <span className="w-full truncate text-center text-2xs">Invite</span>
          </button>
        ) : null}
      </div>

      {links.paused ? (
        <p className="mt-1 flex items-center gap-2 rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs">
          <PauseIcon className="size-3.5 shrink-0" />
          <span className="flex-1">Sharing is paused</span>
          <button
            type="button"
            className="cursor-pointer font-medium text-sidebar-foreground hover:underline"
            onClick={() => void run(() => device.pause(false))}
          >
            Resume
          </button>
        </p>
      ) : null}
      {trouble ? (
        <p role="alert" className="px-2 pt-1 text-destructive-foreground text-xs">
          {trouble}
        </p>
      ) : null}
      {poolOpen && <Suspense fallback={null}><PoolDialog people={people} close={() => setPoolOpen(false)} /></Suspense>}
      <PeopleDialog
        opened={opened ?? (invitation === null ? null : { kind: "join", link: invitation })}
        open={setOpened}
        close={close}
      />
    </section>
  );
}

function Tile({
  person,
  chosen,
  quiet,
  onClick,
}: {
  person: Person;
  chosen: boolean;
  quiet: boolean;
  onClick: () => void;
}) {
  const { name, you, devices } = person;
  const online = devices.some((entry) => entry.online);
  const working = devices.reduce((sum, entry) => sum + entry.working, 0);
  const state = !online ? "offline" : working > 0 ? `${working} working` : "online";
  return (
    <button
      type="button"
      aria-expanded={chosen}
      aria-label={`${you ? "You" : name}, ${state}`}
      title={you ? `${name} (you)` : name}
      onClick={onClick}
      className="group flex min-w-0 cursor-pointer flex-col items-center gap-1 rounded-xl p-1 outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <span className="relative aspect-square w-full max-w-14">
        <Initial
          name={name}
          asleep={!online}
          className={cn(
            "size-full rounded-[28%] outline-2 outline-transparent outline-offset-2 transition-[scale,outline-color,opacity] duration-150 group-hover:scale-104 group-active:scale-98 motion-reduce:transition-none",
            chosen && "outline-primary",
            quiet && "opacity-60 group-hover:opacity-100",
          )}
        />
        {online ? (
          <span
            className={cn(
              "absolute -right-0.5 -bottom-0.5 size-3 rounded-full border-2 border-sidebar",
              working > 0 ? "bg-info" : "bg-success",
            )}
          >
            {working > 0 ? (
              <span className="absolute inset-0 animate-ping rounded-full bg-info opacity-60 motion-reduce:hidden" />
            ) : null}
          </span>
        ) : null}
      </span>
      <span
        className={cn(
          "w-full truncate text-center text-2xs text-sidebar-muted-foreground group-hover:text-sidebar-foreground",
          chosen && "font-medium text-sidebar-foreground",
        )}
      >
        {you ? "You" : name.split(/\s+/)[0]}
      </span>
    </button>
  );
}

function DeviceRow({
  device: { name, here, online, environment, link, problem, working },
  active,
  onNewThread,
  open,
}: {
  device: Device;
  active: boolean;
  onNewThread: (project: ScopedProjectRef) => void;
  open: (opened: Opened) => void;
}) {
  const projects = useProjects()
    .filter(({ environmentId }) => environmentId === environment)
    .toSorted((a, b) => b.updatedAt.localeCompare(a.updatedAt));
  const latest = projects[0];
  // Nobody adds projects on someone else's device.
  const mayAdd = link === null || link.gets === "owner";
  const ready = online && environment !== null && (latest !== undefined || mayAdd);
  const Icon = /book|laptop|air\b/i.test(name) ? LaptopIcon : MonitorIcon;

  let detail = projects.map(({ title }) => title).join(", ");
  if (link?.gets === "none") detail = "Can use your shared projects";
  else if (link && !link.online) detail = "Offline";
  else if (!online) detail = problem ?? "Connecting…";
  else if (!latest) detail = mayAdd ? "Add a project" : "Nothing shared with you yet";

  const start = () => {
    if (environment !== null && latest) onNewThread(scopeProjectRef(environment, latest.id));
    else openCommandPalette({ open: "add-project" });
  };

  return (
    <li className="group/device relative flex items-center">
      <button
        type="button"
        disabled={!ready}
        title={ready ? `${latest ? "New thread" : "Add a project"} on ${name}` : detail}
        onClick={start}
        className={cn(
          "flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset disabled:cursor-default disabled:hover:bg-transparent",
          active && "bg-sidebar-row-active",
          link && "pe-8",
        )}
      >
        <Icon className="size-4 shrink-0 text-(--sidebar-icon-color)" />
        <span className={cn("min-w-0 flex-1", !online && "opacity-60")}>
          <span className="flex items-baseline gap-1.5">
            <span className="truncate font-medium text-sidebar-foreground text-sm">{name}</span>
            <span className="shrink-0 text-2xs text-sidebar-muted-foreground">
              {working > 0 ? `${working} working` : here ? "This device" : ""}
            </span>
          </span>
          <span className="block truncate text-sidebar-muted-foreground text-xs">{detail}</span>
        </span>
        {ready ? (
          <SquarePenIcon className="size-3.5 shrink-0 text-sidebar-muted-foreground opacity-0 group-focus-within/device:opacity-100 group-hover/device:opacity-100" />
        ) : null}
      </button>
      {link ? (
        <Menu>
          <MenuTrigger
            aria-label={`Options for ${name}`}
            className="absolute right-1 flex size-6 cursor-pointer items-center justify-center rounded-md text-sidebar-muted-foreground outline-none hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            <EllipsisIcon className="size-4" />
          </MenuTrigger>
          <MenuPopup align="end" className="w-52">
            {link.gives === "guest" ? (
              <MenuItem onClick={() => open({ kind: "share" })}>
                <FolderKeyIcon />
                Choose shared projects…
              </MenuItem>
            ) : null}
            <MenuItem variant="destructive" onClick={() => open({ kind: "unlink", link })}>
              <UnplugIcon />
              Disconnect…
            </MenuItem>
          </MenuPopup>
        </Menu>
      ) : null}
    </li>
  );
}
