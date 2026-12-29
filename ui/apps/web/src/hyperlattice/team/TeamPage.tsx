import { isTauri } from "@tauri-apps/api/core";
import { PauseIcon, UserPlusIcon } from "lucide-react";
import { type ReactNode, useId, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";

import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { SidebarInset } from "../../components/ui/sidebar";
import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { ownsTitleBar } from "../../env";
import { useNowMinute } from "../../hooks/useNowMinute";
import { cn } from "../../lib/utils";
import { workspaceAreaProps } from "../../lib/workspaceFocus";
import {
  useAllEnvironmentShellsBootstrapped,
  useProjects,
  useQuietThreadShells,
} from "../../state/entities";
import { useEnvironmentProvidersIgnoringCheckedAt } from "../../state/environments";
import { useOthers } from "../activity/ActivityRelay";
import { Avatar } from "../people/Avatar";
import { device, useAction, useLinks } from "../links";
import { type Person, usePeople } from "../people-state";
import { Hint, Problem, TextButton } from "../people/parts";
import { stateOf } from "../people/PersonCard";
import { type Opened, PeopleDialog } from "../PeopleDialogs";
import {
  type Groups,
  matching,
  type Overlap,
  overlapsIn,
  type TeamThread,
  teamThreads,
} from "./team";
import { TeamRow } from "./TeamRow";
import { useOwnChanges } from "./useOwnChanges";

const SHOWN = 8;
const MORE = 20;

const count = ({ needs, working, finished }: Groups) =>
  needs.length + working.length + finished.length;

/** Everyone's agents at once: what waits for you, who works on what, and who gets in whose way. */
export function TeamPage() {
  const { links, problem } = useLinks();
  const people = usePeople();
  const [opened, setOpened] = useState<Opened | null>(null);
  const resume = useAction();
  const add = () => setOpened({ kind: "add" });
  return (
    <SidebarInset
      {...workspaceAreaProps("team", 1)}
      className="h-dvh min-h-0 overflow-hidden overscroll-y-none"
    >
      <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
        <WorkspacePageHeader electron={ownsTitleBar} className="border-b">
          <h1 className="flex-1 font-semibold text-sm">Team</h1>
          {links ? (
            <Button size="sm" variant="ghost" onClick={add}>
              <UserPlusIcon />
              Add people
            </Button>
          ) : null}
        </WorkspacePageHeader>
        <div className="min-h-0 flex-1 overflow-y-auto">
          <div className="mx-auto w-full max-w-4xl space-y-4 px-4 py-6">
            {links === null ? (
              <Hint>
                {problem ??
                  (isTauri()
                    ? "Looking for your team…"
                    : "Open the Hyperlattice app to see your team here.")}
              </Hint>
            ) : (
              <>
                {links.paused ? (
                  <p className="flex items-center gap-2 text-muted-foreground text-sm">
                    <PauseIcon aria-hidden className="size-4 shrink-0" />
                    <span>
                      Sharing is paused, so you only see your own threads.{" "}
                      <TextButton onClick={() => void resume.run(() => device.pause(false))}>
                        Resume
                      </TextButton>
                    </span>
                  </p>
                ) : null}
                <Problem>{resume.problem ?? problem}</Problem>
                <Threads people={people} paused={links.paused} onAdd={add} />
              </>
            )}
          </div>
        </div>
      </div>
      <PeopleDialog opened={opened} people={people} close={() => setOpened(null)} />
    </SidebarInset>
  );
}

function Threads({
  people,
  paused,
  onAdd,
}: {
  people: readonly Person[];
  paused: boolean;
  onAdd: () => void;
}) {
  const projects = useProjects();
  const threads = useQuietThreadShells();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const others = useOthers();
  const now = Date.parse(`${useNowMinute()}:00.000Z`);
  const [picked, setPicked] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [limits, setLimits] = useState({ needs: SHOWN, working: SHOWN, finished: SHOWN });
  // It turns false again each time a device that is off is tried, so the first time counts.
  const loaded = useAllEnvironmentShellsBootstrapped();
  const [looked, setLooked] = useState(loaded);
  if (loaded && !looked) setLooked(true);

  const all = useMemo(() => {
    const visible = paused ? people.filter(({ you }) => you) : people;
    return teamThreads({ people: visible, projects, threads, providers, now });
  }, [people, paused, projects, threads, providers, now]);
  // They may disconnect while only their threads show.
  const person = paused ? null : (people.find(({ key }) => key === picked) ?? null);
  const filtered = person !== null || query.trim() !== "";
  const only = (rows: readonly TeamThread[]) => matching(rows, person?.key ?? null, query);
  const found: Groups = filtered
    ? { needs: only(all.needs), working: only(all.working), finished: only(all.finished) }
    : all;
  const repositories = new Set(
    paused
      ? []
      : others.threads.flatMap(({ state, repository }) => (state === "done" ? [] : [repository])),
  );
  // What only the filter hides counts as shown, so that typing there reads no files again.
  const shown = new Set(
    [found.working, all.working].flatMap((rows) => rows.slice(0, limits.working)),
  );
  const own = useOwnChanges(shown, all.working, repositories);
  // Files are not read for threads that need you, so only those at work can overlap.
  const overlaps = useMemo(
    () => overlapsIn(all.working, new Map([...own, ...others.changes])),
    [all.working, own, others.changes],
  );

  const alone = people.every(({ you }) => you);
  const matches = count(found);
  if (!looked && count(all) === 0) return <Hint>Looking for threads…</Hint>;
  const invite = (
    <div className="space-y-3 rounded-lg border border-border/65 border-dashed p-4">
      <Hint>
        Link someone to see here what their agents work on, what waits for an answer, and when you
        both change the same files.
      </Hint>
      <Button size="sm" variant="outline" onClick={onAdd}>
        <UserPlusIcon />
        Link someone
      </Button>
    </div>
  );
  if (alone && count(all) === 0) {
    return (
      <>
        <Hint>
          Threads that need you, work now or finished in the last 24 hours show here. There are none
          yet.
        </Hint>
        {invite}
      </>
    );
  }
  const group = (name: keyof Groups, heading: string, empty?: string) => (
    <Group
      heading={heading}
      empty={empty}
      rows={found[name]}
      limit={limits[name]}
      overlaps={overlaps}
      onMore={() => setLimits((before) => ({ ...before, [name]: before[name] + MORE }))}
    />
  );
  return (
    <>
      <div className="space-y-2">
        {alone || paused ? null : <Chips people={people} picked={person} onPick={setPicked} />}
        <p role="status" className="sr-only">
          {filtered ? `${matches} ${matches === 1 ? "thread" : "threads"} found` : ""}
        </p>
        <Input
          type="search"
          aria-label="Filter threads"
          placeholder="Filter by title, project, branch or agent"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      </div>
      {group(
        "needs",
        "Needs you",
        filtered ? undefined : looked ? "Nothing needs you." : "Looking for threads…",
      )}
      {group("working", "Working")}
      {group("finished", "Finished lately")}
      {matches === 0 ? <Nothing person={person} query={query.trim()} /> : null}
      {alone ? invite : null}
    </>
  );
}

function Nothing({ person, query }: { person: Person | null; query: string }) {
  if (query !== "") return <Hint>No thread matches the filter.</Hint>;
  if (person === null) return <Hint>No agent worked in the last 24 hours.</Hint>;
  const name = person.you ? "You" : <bdi>{person.name}</bdi>;
  if (!stateOf(person).online) {
    return (
      <Hint>
        {name} {person.you ? "are" : "is"} offline. Threads show here again once a device is back.
      </Hint>
    );
  }
  if (person.devices.every(({ link }) => link?.gets === "none")) {
    return <Hint>{name} shares no threads with you.</Hint>;
  }
  return (
    <Hint>
      {name} had no agent at work in the last 24 hours{person.you ? "" : " that you can see"}.
    </Hint>
  );
}

function Group({
  heading,
  empty,
  rows,
  limit,
  overlaps,
  onMore,
}: {
  heading: string;
  /** Said when there are none. Without it, the group is left out. */
  empty: string | undefined;
  rows: readonly TeamThread[];
  limit: number;
  overlaps: ReadonlyMap<string, Overlap>;
  onMore: () => void;
}) {
  const id = useId();
  const list = useRef<HTMLUListElement>(null);
  if (rows.length === 0 && empty === undefined) return null;
  const hidden = rows.length - limit;
  const shown = rows.slice(0, limit);
  const showMore = () => {
    if (hidden > MORE) return onMore();
    // The button goes away. Whoever uses the keyboard goes on at the first thread it showed.
    flushSync(onMore);
    list.current?.children[limit]?.querySelector("button")?.focus();
  };
  return (
    <section aria-labelledby={id}>
      <h2 id={id} className="px-2 pb-1 font-medium text-sm">
        {heading}
        {rows.length > 0 ? (
          <span className="ps-1.5 font-normal text-muted-foreground tabular-nums">
            {rows.length}
          </span>
        ) : null}
      </h2>
      {rows.length === 0 ? (
        <div className="px-2">
          <Hint>{empty}</Hint>
        </div>
      ) : (
        <ul ref={list}>
          {shown.map((row) => (
            <TeamRow key={row.key} row={row} overlap={overlaps.get(row.key)} />
          ))}
        </ul>
      )}
      {hidden > 0 ? (
        <Button size="sm" variant="ghost" onClick={showMore}>
          Show {Math.min(hidden, MORE)} more<span className="sr-only"> in {heading}</span>
        </Button>
      ) : null}
      {/* Below the list, so that no row moves when it comes. */}
      {shown.some(({ key }) => overlaps.has(key)) ? (
        <div className="px-2 pt-1">
          <Hint>
            A warning means that threads of different people change the same files. Agree on who goes
            first, or the changes may conflict.
          </Hint>
        </div>
      ) : null}
    </section>
  );
}

function Chips({
  people,
  picked,
  onPick,
}: {
  people: readonly Person[];
  picked: Person | null;
  onPick: (key: string | null) => void;
}) {
  const chip = (key: string | null, content: ReactNode) => {
    const on = key === (picked?.key ?? null);
    return (
      <button
        key={key ?? "everyone"}
        type="button"
        aria-pressed={on}
        onClick={() => onPick(on ? null : key)}
        className={cn(
          "flex h-7 max-w-60 cursor-pointer items-center gap-1.5 rounded-full border px-2.5 text-xs outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring",
          on ? "border-foreground/40 bg-accent font-medium" : "border-border/65",
        )}
      >
        {content}
      </button>
    );
  };
  return (
    <div
      role="group"
      aria-label="Whose threads to show"
      className="flex max-h-24 flex-wrap gap-1.5 overflow-y-auto p-0.5"
    >
      {chip(null, "Everyone")}
      {people.map((person) => {
        const { online } = stateOf(person);
        return chip(
          person.key,
          <>
            <Avatar
              person={person.key}
              name={person.name}
              asleep={!online}
              className="size-4 shrink-0 rounded-[28%]"
            />
            <bdi className="truncate">{person.you ? "You" : person.name}</bdi>
            {online ? null : <span className="shrink-0 text-muted-foreground">offline</span>}
          </>,
        );
      })}
    </div>
  );
}
