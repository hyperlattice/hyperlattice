import { EnvironmentId, type ScopedProjectRef } from "@t3tools/contracts";
import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import {
  ChevronRightIcon,
  EllipsisIcon,
  FolderKeyIcon,
  LaptopIcon,
  MonitorIcon,
  PauseIcon,
  PlayIcon,
  PlusIcon,
  SquarePenIcon,
  UnplugIcon,
  UserPlusIcon,
} from "lucide-react";
import { type ReactNode, useId, useState } from "react";

import {
  Menu,
  MenuCheckboxItem,
  MenuItem,
  MenuPopup,
  MenuSeparator,
  MenuTrigger,
} from "../components/ui/menu";
import { SidebarHeaderIconButton } from "../components/sidebar/SidebarThreadHeader";
import { cn } from "../lib/utils";
import { useProjects } from "../state/entities";
import { Initial } from "./Initial";
import { daemon, useDaemon } from "./daemon";
import { type Opened, PeopleDialog } from "./PeopleDialogs";
import { nameOf, peopleOf, type Person, useAction, workingOn } from "./group";
import type { Machine } from "./protocol";

const environmentOf = (machine: Machine) => EnvironmentId.make(machine.id);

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
  const snapshot = useDaemon();
  const [alone, setAlone] = useState(false);
  const [opened, setOpened] = useState<Opened | null>(null);
  const { problem, run } = useAction();
  const heading = useId();
  const people = peopleOf(snapshot);
  const { settings, requests, waiting } = snapshot;
  const everyone = people.flatMap(({ machines }) => machines.map(environmentOf));

  // The list below shows only the chosen person's threads, so its filter also says who that is.
  const chosen =
    people.length > 1
      ? people.find(({ machines }) => {
          const theirs = new Set(machines.map(environmentOf));
          return everyone.every((id) => excluded.has(id) !== theirs.has(id));
        })
      : alone
        ? people[0]
        : undefined;
  const choose = (person: Person) => {
    if (people.length < 2) return setAlone(!alone);
    const theirs = new Set(person.machines.map(environmentOf));
    onFilter(new Set(person === chosen ? [] : everyone.filter((id) => !theirs.has(id))));
  };

  return (
    <section aria-labelledby={heading} className="px-(--sidebar-content-inset) pt-1 pb-1">
      <div className="flex h-7 items-center ps-2">
        <h2
          id={heading}
          className="flex-1 select-none font-medium text-sidebar-muted-foreground text-xs"
        >
          People
        </h2>
        <SidebarHeaderIconButton
          label="Add people and devices"
          onClick={() => setOpened({ kind: "invite" })}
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
              Choose what to share…
            </MenuItem>
            <MenuItem
              disabled={!settings}
              onClick={() => void run(() => daemon.change(({ paused }) => ({ paused: !paused })))}
            >
              {settings?.paused ? <PlayIcon /> : <PauseIcon />}
              {settings?.paused ? "Resume sharing" : "Pause sharing"}
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => setOpened({ kind: "invite" })}>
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
              {chosen.machines.map((machine) => (
                <Device
                  key={machine.id}
                  machine={machine}
                  active={active === environmentOf(machine)}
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
            onClick={() => setOpened({ kind: "invite" })}
            className="group flex cursor-pointer flex-col items-center gap-1 rounded-xl p-1 text-sidebar-muted-foreground outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            <span className="flex aspect-square w-full max-w-14 items-center justify-center rounded-[28%] border-[1.5px] border-sidebar-muted-foreground/35 border-dashed group-hover:border-sidebar-muted-foreground/70">
              <UserPlusIcon className="size-4.5" />
            </span>
            <span className="w-full truncate text-center text-2xs">Invite</span>
          </button>
        ) : null}
      </div>

      <ul className="mt-1 flex flex-col gap-px empty:hidden">
        {requests.map((request) => (
          <Ask
            key={request.thread.id}
            name={request.name}
            onClick={() => setOpened({ kind: "request", request })}
          >
            wants to start a thread
          </Ask>
        ))}
        {waiting.map((message) => (
          <Ask
            key={message.id}
            name={message.name}
            onClick={() => setOpened({ kind: "message", message })}
          >
            wrote to your agent
          </Ask>
        ))}
        {settings?.paused ? (
          <li className="flex items-center gap-2 rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs">
            <PauseIcon className="size-3.5 shrink-0" />
            <span className="flex-1">Sharing is paused</span>
            <button
              type="button"
              className="cursor-pointer font-medium text-sidebar-foreground hover:underline"
              onClick={() => void run(() => daemon.change(() => ({ paused: false })))}
            >
              Resume
            </button>
          </li>
        ) : null}
      </ul>
      {problem ? (
        <p role="alert" className="px-2 pt-1 text-destructive-foreground text-xs">
          {problem}
        </p>
      ) : null}
      <PeopleDialog opened={opened} close={() => setOpened(null)} />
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
  const { name, you, online, working, asks } = person;
  const state = !online ? "offline" : working > 0 ? `${working} working` : "online";
  return (
    <button
      type="button"
      aria-expanded={chosen}
      aria-label={`${you ? "You" : name}, ${state}${asks > 0 ? `, ${asks} waiting for you` : ""}`}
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
        {asks > 0 ? (
          <span className="absolute -top-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full border-2 border-sidebar bg-warning px-0.5 font-semibold text-[10px] text-black tabular-nums leading-none">
            {asks}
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

function Device({
  machine,
  active,
  onNewThread,
  open,
}: {
  machine: Machine;
  active: boolean;
  onNewThread: (project: ScopedProjectRef) => void;
  open: (opened: Opened) => void;
}) {
  const { status, threads, settings } = useDaemon();
  const environment = environmentOf(machine);
  const projects = useProjects()
    .filter(({ environmentId }) => environmentId === environment)
    .toSorted((a, b) => b.updatedAt.localeCompare(a.updatedAt));
  const { problem, run } = useAction();
  const here = machine.id === status?.machine.id;
  const working = workingOn(machine.id, threads.values());
  const latest = projects[0];
  const ready = machine.online && latest !== undefined && machine.agents.length > 0;
  const welcome = settings?.welcome.includes(machine.id) ?? false;
  const Icon = /book|laptop|air\b/i.test(machine.name) ? LaptopIcon : MonitorIcon;

  let detail = projects.map(({ title }) => title).join(", ");
  if (problem) detail = problem;
  else if (!machine.online) detail = "Offline";
  else if (!latest) detail = here ? "No projects yet" : "Nothing shared with you yet";
  else if (machine.agents.length === 0) detail = "No Claude or Codex to start there";

  return (
    <li className="group/device relative flex items-center">
      <button
        type="button"
        disabled={!ready}
        title={ready ? `New thread on ${machine.name}` : undefined}
        onClick={() => latest && onNewThread(scopeProjectRef(environment, latest.id))}
        className={cn(
          "flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset disabled:cursor-default disabled:hover:bg-transparent",
          active && "bg-sidebar-row-active",
          !here && "pe-8",
        )}
      >
        <Icon className="size-4 shrink-0 text-(--sidebar-icon-color)" />
        <span className={cn("min-w-0 flex-1", !machine.online && "opacity-60")}>
          <span className="flex items-baseline gap-1.5">
            <span className="truncate font-medium text-sidebar-foreground text-sm">
              {machine.name}
            </span>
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
      {here ? null : (
        <Menu>
          <MenuTrigger
            aria-label={`Options for ${machine.name}`}
            className="absolute right-1 flex size-6 cursor-pointer items-center justify-center rounded-md text-sidebar-muted-foreground outline-none hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            <EllipsisIcon className="size-4" />
          </MenuTrigger>
          <MenuPopup align="end" className="w-72">
            <MenuCheckboxItem
              checked={welcome}
              onCheckedChange={(on) =>
                void run(() =>
                  daemon.change((now) => ({
                    welcome: on
                      ? [...new Set([...now.welcome, machine.id])]
                      : now.welcome.filter((id) => id !== machine.id),
                  })),
                )
              }
            >
              {nameOf(machine)} can start threads here without asking
            </MenuCheckboxItem>
            <MenuSeparator />
            <MenuItem
              variant="destructive"
              onClick={() => open({ kind: "unpair", machine: machine.id })}
            >
              <UnplugIcon />
              Disconnect…
            </MenuItem>
          </MenuPopup>
        </Menu>
      )}
    </li>
  );
}

function Ask({
  name,
  onClick,
  children,
}: {
  name: string;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <li>
      <button
        type="button"
        onClick={onClick}
        className="flex w-full cursor-pointer items-center gap-2 rounded-lg bg-warning/10 px-2 py-1.5 text-left text-xs outline-none hover:bg-warning/18 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
      >
        <Initial name={name} className="size-5 shrink-0 rounded-md" />
        <span className="min-w-0 flex-1 truncate">
          <b className="font-medium">{name}</b> {children}
        </span>
        <ChevronRightIcon className="size-3.5 shrink-0 text-sidebar-muted-foreground" />
      </button>
    </li>
  );
}
