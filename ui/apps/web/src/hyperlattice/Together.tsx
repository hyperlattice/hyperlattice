import { EnvironmentId, ProjectId, type ThreadId } from "@t3tools/contracts";
import { useCallback, useId, useState, useSyncExternalStore } from "react";

import { ThreadDetailsSection } from "../components/chat/ThreadDetailsSection";
import { InlineButton } from "../components/ui/button";
import { Switch } from "../components/ui/switch";
import { Initial } from "./Initial";
import { roomOf, watchChat } from "./chats";
import { daemon, useDaemon } from "./daemon";
import { nextThread } from "./environment";
import { type Opened, PeopleDialog } from "./PeopleDialogs";
import { isShared, nameOf, useAction } from "./group";
import type { Thread } from "./protocol";
import { sessionOf, watchStarts } from "./starts";

/** Under the new thread's title: where it starts and who can open it. */
export function StartsOn({
  environmentId,
  projectId,
}: {
  environmentId: EnvironmentId;
  projectId: ProjectId;
}) {
  const snapshot = useDaemon();
  const joinable = useSyncExternalStore(nextThread.subscribe, nextThread.isJoinable);
  const [opened, setOpened] = useState<Opened | null>(null);
  const { machines, status, worktrees } = snapshot;
  const machine = [...machines.values()].find(({ id }) => EnvironmentId.make(id) === environmentId);
  // Alone there is nobody to say this to.
  if (!machine || machines.size < 2) return null;
  const here = machine.id === status?.machine.id;
  const trees = [...worktrees.values()].filter(
    (tree) => tree.machine === machine.id && ProjectId.make(tree.repo.id) === projectId,
  );
  const shared = isShared(
    snapshot,
    trees.map(({ id }) => id),
  );
  const name = nameOf(machine);
  return (
    <div className="pointer-events-auto mt-4 flex max-w-full flex-wrap items-center justify-center gap-x-2.5 gap-y-1.5 text-muted-foreground text-sm">
      <span className="flex min-w-0 items-center gap-2">
        <Initial name={name} className="size-6 shrink-0 rounded-md" />
        <span className="min-w-0 truncate">
          Starts on <span className="font-medium text-foreground">{machine.name}</span>
        </span>
      </span>
      <span aria-hidden className="text-muted-foreground/40">
        ·
      </span>
      {!here ? (
        <span>
          {name} may need to allow it. It can edit this project at most, and everyone can join.
        </span>
      ) : shared ? (
        <label className="flex cursor-pointer items-center gap-2">
          <Switch size="sm" checked={joinable} onCheckedChange={nextThread.setJoinable} />
          {joinable ? "Everyone can join" : "Only you can open it"}
        </label>
      ) : (
        <span>
          Only you.{" "}
          <InlineButton onClick={() => setOpened({ kind: "share" })}>Share a project</InlineButton>{" "}
          to let others join
        </span>
      )}
      <PeopleDialog opened={opened} close={() => setOpened(null)} />
    </div>
  );
}

const NOBODY: readonly string[] = [];

function useViewers(thread: Thread | undefined) {
  const id = thread?.id;
  const machine = thread?.machine;
  const subscribe = useCallback(
    (listener: () => void) => (id && machine ? watchChat(machine, id, listener) : () => {}),
    [id, machine],
  );
  return useSyncExternalStore(subscribe, () => (id && roomOf(id)?.conversation?.viewers) || NOBODY);
}

/** In a thread's details: who is watching, and whether others may join. */
export function PeopleInThread({
  environmentId,
  threadId,
}: {
  environmentId: EnvironmentId;
  threadId: ThreadId;
}) {
  const snapshot = useDaemon();
  const [opened, setOpened] = useState<Opened | null>(null);
  const { problem, run } = useAction();
  const heading = useId();
  const { machines, status, threads, settings } = snapshot;
  // A thread started here gets its session while it is on screen.
  const session = useSyncExternalStore(watchStarts, () => sessionOf(threadId));
  const thread = [...threads.values()].find(({ id }) => id === session);
  const machine = [...machines.values()].find(({ id }) => EnvironmentId.make(id) === environmentId);
  const viewers = useViewers(thread);
  if (!thread || !machine || !settings || machines.size < 2) return null;
  const here = machine.id === status?.machine.id;
  const open = settings.open_chats.includes(thread.id);
  const shared = isShared(snapshot, thread.worktrees);
  const toggle = (on: boolean) =>
    void run(() =>
      daemon.change(({ open_chats }) => ({
        open_chats: [...open_chats.filter((id) => id !== thread.id), ...(on ? [thread.id] : [])],
      })),
    );
  const present = here ? viewers : [nameOf(machine), ...viewers];
  return (
    <ThreadDetailsSection headingId={heading} title="People" separated={false}>
      <div className="space-y-2 px-2.5 text-[13px]">
        {present.length > 0 ? (
          <ul className="flex flex-wrap gap-x-3 gap-y-1.5">
            {present.map((name, index) => (
              <li key={`${name}:${index}`} className="flex min-w-0 items-center gap-1.5">
                <Initial name={name} className="size-5 shrink-0 rounded-md" />
                <span className="truncate">{name}</span>
              </li>
            ))}
          </ul>
        ) : null}
        {here ? (
          <label className="flex min-h-6 cursor-pointer items-center gap-2">
            <span className="flex-1 font-medium text-foreground/80">Let people join</span>
            <Switch size="sm" checked={open} onCheckedChange={toggle} />
          </label>
        ) : null}
        <p className="text-muted-foreground text-xs leading-relaxed">
          {!here ? (
            `Runs on ${machine.name}. ${nameOf(machine)} may need to allow what you write.`
          ) : open && !shared ? (
            <>
              Nobody can yet, because its project is private.{" "}
              <InlineButton onClick={() => setOpened({ kind: "share" })}>Share it</InlineButton>
            </>
          ) : open ? (
            "Others can read this chat and write in it. Text that looks like a key is removed, but this doesn't catch everything."
          ) : (
            "Only you can read this chat."
          )}
        </p>
        {problem ? (
          <p role="alert" className="text-destructive-foreground text-xs">
            {problem}
          </p>
        ) : null}
      </div>
      <PeopleDialog opened={opened} close={() => setOpened(null)} />
    </ThreadDetailsSection>
  );
}
