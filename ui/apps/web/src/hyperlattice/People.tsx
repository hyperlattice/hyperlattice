import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type {
  ContextMenuSource,
  EnvironmentId,
  ScopedProjectRef,
  ScopedThreadRef,
} from "@t3tools/contracts";
import { useRouter } from "@tanstack/react-router";
import { EllipsisIcon, PauseIcon, PlusIcon, UserPlusIcon } from "lucide-react";
import { Fragment, lazy, Suspense, useEffect, useId, useRef, useState } from "react";

import { openCommandPalette } from "../commandPaletteBus";
import { SidebarHeaderIconButton } from "../components/sidebar/SidebarThreadHeader";
import { useSidebarMobile } from "../components/ui/sidebar";
import { useCopyToClipboard } from "../hooks/useCopyToClipboard";
import { readLocalApi } from "../localApi";
import { useProjects } from "../state/entities";
import { AppList } from "./apps/AppList";
import { device, useAction, useLinks } from "./links";
import { type Person, usePeople, useSignIns } from "./people-state";
import { type Opened, PeopleDialog } from "./PeopleDialogs";
import { Devices } from "./people/Devices";
import {
  type Choice,
  deviceMenu,
  type Entry,
  personMenu,
  sectionMenu,
  toChoice,
  toItems,
} from "./people/menus";
import { onlyShown, othersThan, sharesName } from "./people/sharing";
import { menuHandlers, Tile } from "./people/Tile";
import { RoomList } from "./rooms/RoomList";
import { talkPath } from "./talk/order";
import { TalkList } from "./talk/TalkList";
import { newMessageId, say, toPersonId, useTalks } from "./talk/talks";
import { TeamLink } from "./team/TeamLink";

const PoolDialog = lazy(async () => ({ default: (await import("./PoolDialog")).PoolDialog }));

const NOBODY: ReadonlySet<EnvironmentId> = new Set();

/** Who is here. Choosing a person shows their devices, and choosing one starts a thread on it. */
export function People({
  excluded,
  onFilter,
  onNewThread,
  onOpenThread,
  active,
}: {
  /** The devices whose threads the list below leaves out. */
  excluded: ReadonlySet<EnvironmentId>;
  onFilter: (excluded: ReadonlySet<EnvironmentId>) => void;
  onNewThread: (project: ScopedProjectRef) => void;
  onOpenThread: (thread: ScopedThreadRef) => void;
  /** The device of the thread on screen. */
  active: EnvironmentId | null;
}) {
  const { links, problem: unreachable, invitation, destination } = useLinks();
  const { history } = useRouter();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  useEffect(() => {
    if (destination === null) return;
    device.arrive();
    history.push(destination);
  }, [destination, history]);
  const [picked, setPicked] = useState<string | null>(null);
  const [opened, setOpened] = useState<Opened | null>(null);
  const [poolOpen, setPoolOpen] = useState(false);
  const { problem, run } = useAction();
  const { copyToClipboard } = useCopyToClipboard();
  const heading = useId();
  const drawer = useId();
  useSignIns();
  const people = usePeople();
  const projects = useProjects();
  const talks = useTalks();
  const only = onlyShown(people, excluded);
  useKeptFilter(people, only, onFilter);
  if (!links) return null;

  // The filter outlives a restart, so it also says whose devices to show.
  const chosen = people.find(({ key }) => key === picked) ?? only;
  const showOnly = (person: Person) => {
    setPicked(person.key);
    onFilter(othersThan(person, people) ?? NOBODY);
  };
  const showEveryone = () => {
    setPicked(null);
    onFilter(NOBODY);
  };
  const close = () => {
    setOpened(null);
    device.dismissInvitation();
  };

  const carryOut = (choice: Choice) => {
    switch (choice.do) {
      case "start":
        return onNewThread(choice.project);
      case "add project":
        return openCommandPalette({ open: "add-project" });
      case "show only": {
        const person = people.find(({ key }) => key === choice.person);
        return person && showOnly(person);
      }
      case "show everyone":
        return showEveryone();
      case "open":
        return setOpened(choice.opened);
      case "pool":
        return setPoolOpen(true);
      case "message":
        if (isMobile) setOpenMobile(false);
        return history.push(talkPath(choice.person));
      case "ask for past":
        return void run(async () => {
          await say.tell(
            toPersonId(choice.person),
            newMessageId(),
            "Can you share your earlier threads with me?",
            null,
          );
          history.push(talkPath(choice.person));
        });
      case "pause":
        return void run(() => device.pause(choice.paused));
      case "copy":
        return copyToClipboard(choice.text);
      default: {
        const _exhaustive: never = choice;
        return _exhaustive;
      }
    }
  };
  const menu =
    (entries: readonly Entry[]) => (at: { x: number; y: number }, source: ContextMenuSource) =>
      void readLocalApi()
        ?.contextMenu.show(toItems(entries), at, source, { minWidth: 176 })
        .then((id) => {
          const choice = id === null ? null : toChoice(id);
          if (choice) carryOut(choice);
        });
  const showSectionMenu = menu(sectionMenu(links.paused));

  const trouble = problem ?? unreachable;
  return (
    <>
      <section
        aria-labelledby={heading}
        className="px-(--sidebar-content-inset) pt-1 pb-1"
        onContextMenu={menuHandlers(showSectionMenu).onContextMenu}
      >
        <div className="flex h-7 items-center ps-2">
          <h2
            id={heading}
            className="flex-1 select-none font-medium text-sidebar-muted-foreground text-xs"
          >
            People
          </h2>
          <SidebarHeaderIconButton
            label="Add people and devices"
            onClick={() => setOpened({ kind: "add" })}
          >
            <PlusIcon />
          </SidebarHeaderIconButton>
          <SidebarHeaderIconButton
            label="Sharing options"
            aria-haspopup="menu"
            onClick={(event) => {
              const { left, bottom } = event.currentTarget.getBoundingClientRect();
              showSectionMenu(
                { x: left, y: bottom + 4 },
                event.detail === 0 ? "keyboard" : "mouse",
              );
            }}
            onKeyDown={menuHandlers(showSectionMenu).onKeyDown}
          >
            <EllipsisIcon />
          </SidebarHeaderIconButton>
        </div>

        {/* The devices follow their tile, and the tiles after it still fill its row. */}
        <div className="grid max-h-[45vh] grid-flow-row-dense grid-cols-[repeat(auto-fill,3rem)] justify-between gap-y-1 overflow-y-auto px-1 [scrollbar-width:thin]">
          {people.map((person) => {
            const open = person === chosen;
            return (
              <Fragment key={person.key}>
                <Tile
                  person={person}
                  open={open}
                  controls={drawer}
                  unread={talks?.find((talk) => talk.person.id === person.key)?.unread ?? 0}
                  onClick={() => (open ? showEveryone() : showOnly(person))}
                  onMenu={menu(
                    personMenu(person, {
                      projects,
                      paused: links.paused,
                      only: person === only,
                      canFilter: othersThan(person, people) !== null,
                    }),
                  )}
                  onOpenThread={onOpenThread}
                  onMessage={() => carryOut({ do: "message", person: person.key })}
                  onChooseAi={() => setOpened({ kind: "ai", person: person.key })}
                />
                {open ? (
                  <Devices
                    id={drawer}
                    person={person}
                    projects={projects}
                    active={active}
                    only={person === only}
                    sameName={sharesName(person, people)}
                    onMessage={() => carryOut({ do: "message", person: person.key })}
                    onShare={() => setOpened({ kind: "share", person: person.key })}
                    onStart={(project) =>
                      carryOut(
                        project
                          ? {
                              do: "start",
                              project: scopeProjectRef(project.environmentId, project.id),
                            }
                          : { do: "add project" },
                      )
                    }
                    onMenu={(entry) => menu(deviceMenu(person, entry, projects))}
                    onShowEveryone={showEveryone}
                  />
                ) : null}
              </Fragment>
            );
          })}
          {people.length === 1 ? (
            <button
              type="button"
              onClick={() => setOpened({ kind: "add" })}
              className="group col-start-2 -col-end-1 row-start-1 my-1 ms-1 flex h-10 cursor-pointer items-center gap-2 rounded-lg border border-sidebar-muted-foreground/35 border-dashed px-2.5 text-left outline-none hover:border-sidebar-muted-foreground/70 hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring"
            >
              <UserPlusIcon className="size-4 shrink-0 text-(--sidebar-icon-color)" />
              <span className="truncate font-medium text-sidebar-muted-foreground text-xs group-hover:text-sidebar-foreground">
                Add people
              </span>
            </button>
          ) : null}
        </div>

        {links.paused ? (
          <p className="mt-1 flex items-center gap-2 rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs">
            <PauseIcon className="size-3.5 shrink-0" />
            <span className="flex-1">
              <span className="block">Sharing is paused</span>
              <span className="block">What others had running here was stopped.</span>
            </span>
            <button
              type="button"
              className="cursor-pointer rounded-sm font-medium text-sidebar-foreground outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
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
      </section>
      <TeamLink people={people} />
      <TalkList people={people} />
      <RoomList />
      <AppList />
      {poolOpen ? (
        <Suspense fallback={null}>
          <PoolDialog people={people} close={() => setPoolOpen(false)} />
        </Suspense>
      ) : null}
      <PeopleDialog
        opened={opened ?? (invitation === null ? null : { kind: "join", link: invitation })}
        people={people}
        close={close}
      />
    </>
  );
}

/** Devices come and go. The list stays down to one person when it was. */
function useKeptFilter(
  people: readonly Person[],
  only: Person | undefined,
  onFilter: (excluded: ReadonlySet<EnvironmentId>) => void,
) {
  const environments = JSON.stringify(
    people.flatMap((person) => person.devices.map(({ environment }) => environment)).toSorted(),
  );
  const before = useRef({ environments, only: only?.key });
  useEffect(() => {
    const last = before.current;
    before.current = { environments, only: only?.key };
    if (last.environments === environments || last.only === undefined || only) return;
    const person = people.find(({ key }) => key === last.only);
    onFilter((person && othersThan(person, people)) ?? NOBODY);
  });
}
