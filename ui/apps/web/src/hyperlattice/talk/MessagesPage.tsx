import { useRouter } from "@tanstack/react-router";
import { EllipsisIcon, PauseIcon, XIcon } from "lucide-react";
import {
  type Dispatch,
  type ReactNode,
  type SetStateAction,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";

import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../../components/ui/alert-dialog";
import { Button } from "../../components/ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../../components/ui/menu";
import { SidebarInset } from "../../components/ui/sidebar";
import { ownsTitleBar } from "../../env";
import { workspaceAreaProps } from "../../lib/workspaceFocus";
import { Avatar } from "../people/Avatar";
import { device, useAction, useLinks } from "../links";
import { type Person, usePeople } from "../people-state";
import { Hint, Problem, TextButton } from "../people/parts";
import { stateOf } from "../people/PersonCard";
import { shortName } from "../people/sharing";
import { RoomPage } from "../rooms/RoomPage";
import { isRoomId } from "../rooms/rooms";
import { Composer } from "./Composer";
import { Messages, type Names } from "./Messages";
import { entriesOf, talkPath } from "./order";
import { type Message, type MessageId, say, toPersonId, useTalk, useTalks } from "./talks";

const PAGE = 60;

export type MessagesSearch = {
  with?: string | undefined;
  thread?: string | undefined;
  /** A group chat with bots, instead of a person. */
  room?: string | undefined;
};

export function MessagesPage({ search }: { search: MessagesSearch }) {
  const { links, problem } = useLinks();
  const people = usePeople();
  const talks = useTalks();
  const { history } = useRouter();
  const person = people.find(({ key, you }) => key === search.with && !you);
  const summary = talks?.find((talk) => talk.person.id === search.with);
  // They stay readable after you disconnect.
  const name = person?.name ?? summary?.person.name;

  if (isRoomId(search.room)) {
    return (
      <Shell>
        <RoomPage key={search.room} id={search.room} you={links?.person.name ?? "You"} />
      </Shell>
    );
  }
  if (search.with === undefined || !links || name === undefined) {
    const others = people.filter(({ you }) => !you);
    return (
      <Shell>
        <Header />
        <div className="min-h-0 flex-1 overflow-y-auto">
          <div className="mx-auto w-full max-w-md px-4 py-10">
            {links === null || talks === null ? (
              <Hint>{problem ?? "Looking for your messages…"}</Hint>
            ) : others.length === 0 ? (
              <Hint>
                Nobody is connected yet. Add people with the + next to People in the sidebar, then
                write to them here.
              </Hint>
            ) : (
              <>
                <h2 className="px-2 pb-2 font-medium text-sm">Who do you want to write to?</h2>
                <ul>
                  {others.map((other) => (
                    <li key={other.key}>
                      <button
                        type="button"
                        onClick={() => history.push(talkPath(other.key))}
                        className="flex w-full cursor-pointer items-center gap-3 rounded-lg px-2 py-2 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                      >
                        <Avatar
                          person={other.key}
                          name={other.name}
                          asleep={!stateOf(other).online}
                          className="size-9 shrink-0 rounded-[28%]"
                        />
                        <span className="min-w-0">
                          <span className="block truncate font-medium text-sm">{other.name}</span>
                          <span className="block text-muted-foreground text-xs">
                            {stateOf(other).label}
                          </span>
                        </span>
                      </button>
                    </li>
                  ))}
                </ul>
              </>
            )}
          </div>
        </div>
      </Shell>
    );
  }
  const connected = person !== undefined || summary?.connected === true;
  return (
    <Conversation
      key={search.with}
      id={search.with}
      person={person}
      names={{ you: links.person.name, them: name, id: search.with }}
      paused={links.paused}
      disabled={connected ? null : `You are not connected with ${name} any more`}
      thread={(search.thread as MessageId | undefined) ?? null}
      open={(thread) => history.push(talkPath(search.with ?? "", thread))}
      leave={() => history.push("/messages")}
    />
  );
}

const Shell = ({ children, beside }: { children: ReactNode; beside?: ReactNode }) => (
  <SidebarInset
    {...workspaceAreaProps("messages", 1)}
    className="h-dvh min-h-0 overflow-hidden overscroll-y-none"
  >
    <div className="flex min-h-0 min-w-0 flex-1">
      <div className="@container relative flex min-h-0 min-w-0 flex-1 bg-background">
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">{children}</div>
        {beside}
      </div>
    </div>
  </SidebarInset>
);

const Header = ({ children }: { children?: ReactNode }) => (
  <WorkspacePageHeader electron={ownsTitleBar} className="border-b">
    {children ?? <h1 className="font-semibold text-sm">Messages</h1>}
  </WorkspacePageHeader>
);

function Conversation({
  id,
  person,
  names,
  paused,
  disabled,
  thread,
  open,
  leave,
}: {
  id: string;
  /** Nobody after you disconnected. */
  person: Person | undefined;
  names: Names;
  paused: boolean;
  disabled: string | null;
  thread: MessageId | null;
  open: (thread: MessageId | null) => void;
  leave: () => void;
}) {
  const personId = toPersonId(id);
  const [limit, setLimit] = useState(PAGE);
  const { talk, problem } = useTalk(personId, null, limit);
  const messages = talk?.messages;
  const [newFrom, setNewFrom] = useState<MessageId | null>(null);
  const entries = entriesOf(messages ?? [], newFrom);
  useMarkRead(entries.map(({ message }) => message), setNewFrom);
  const list = useRef<HTMLDivElement>(null);
  const resume = useAction();
  const summary = useTalks()?.find((talked) => talked.person.id === id);
  // Someone may answer a message far above what is loaded.
  const elsewhere = summary?.fresh.find(
    ({ reply_to }) =>
      reply_to !== null &&
      reply_to !== thread &&
      !entries.some(({ message }) => message.id === reply_to),
  )?.reply_to;
  const status = person ? stateOf(person) : null;
  const short = shortName(names.them);

  return (
    <Shell
      beside={
        thread ? (
          <Thread
            key={thread}
            id={id}
            root={thread}
            names={names}
            disabled={disabled}
            close={() => open(null)}
          />
        ) : null
      }
    >
      <Header>
        <Avatar
          person={names.id}
          name={names.them}
          asleep={status !== null && !status.online}
          className="size-6 shrink-0 rounded-[28%]"
        />
        <h1 className="truncate font-semibold text-sm">{names.them}</h1>
        {status ? (
          <span className="shrink-0 text-muted-foreground text-xs">{status.label}</span>
        ) : null}
        <span className="flex-1" />
        <More name={names.them} empty={messages?.length === 0} id={id} leave={leave} />
      </Header>
      <div ref={list} className="flex min-h-0 flex-1 flex-col-reverse overflow-y-auto">
        <div className="mx-auto w-full max-w-4xl py-4">
          {talk?.more ? (
            <div className="flex justify-center py-2">
              <Button size="sm" variant="ghost" onClick={() => setLimit(limit + PAGE)}>
                Show older messages
              </Button>
            </div>
          ) : null}
          {messages?.length === 0 ? (
            <div className="px-4 py-6">
              <Avatar person={names.id} name={names.them} className="size-12 rounded-[28%]" />
              <p className="pt-3 font-semibold">{names.them}</p>
              <Hint>
                This is the start of your messages. They go from your devices to theirs, encrypted
                on the way.
              </Hint>
            </div>
          ) : null}
          <Messages
            entries={entries}
            names={names}
            newFrom={newFrom}
            openThread={thread}
            onOpenThread={open}
          />
        </div>
      </div>
      <div className="mx-auto w-full max-w-4xl">
        <div className="space-y-1 px-4 pb-1.5 empty:hidden">
          {problem || resume.problem ? <Problem>{problem ?? resume.problem}</Problem> : null}
          {elsewhere ? (
            <p className="text-sm">
              <TextButton onClick={() => open(elsewhere)}>New reply to an older message</TextButton>
            </p>
          ) : null}
          {paused ? (
            <p className="flex items-center gap-2 text-muted-foreground text-xs">
              <PauseIcon className="size-3.5 shrink-0" />
              <span>
                Sharing is paused, so {short}'s messages reach you when you{" "}
                <TextButton onClick={() => void resume.run(() => device.pause(false))}>
                  resume
                </TextButton>
                .
              </span>
            </p>
          ) : null}
        </div>
        <Composer
          person={personId}
          replyTo={null}
          placeholder={`Message ${short}`}
          disabled={disabled}
          onSent={() => {
            setNewFrom(null);
            list.current?.scrollTo({ top: 0 });
          }}
        />
      </div>
    </Shell>
  );
}

function Thread({
  id,
  root,
  names,
  disabled,
  close,
}: {
  id: string;
  root: MessageId;
  names: Names;
  disabled: string | null;
  close: () => void;
}) {
  const personId = toPersonId(id);
  const heading = useId();
  const { talk, problem } = useTalk(personId, root, 1);
  const messages = talk?.messages;
  const [newFrom, setNewFrom] = useState<MessageId | null>(null);
  useMarkRead(messages ?? [], setNewFrom);
  const list = useRef<HTMLDivElement>(null);
  // Everything in a thread is on one level here.
  const flat = (messages ?? []).map((message) => ({ ...message, reply_to: null }));
  const [first, ...replies] = flat;
  return (
    <section
      aria-labelledby={heading}
      onKeyDown={(event) => {
        if (event.key === "Escape" && !event.defaultPrevented) close();
      }}
      className="absolute inset-0 z-10 flex min-h-0 flex-col bg-background @3xl:static @3xl:w-96 @3xl:shrink-0 @3xl:border-s"
    >
      <Header>
        <h2 id={heading} className="flex-1 font-semibold text-sm">
          Thread
        </h2>
        <Button size="icon-sm" variant="ghost" aria-label="Close thread" onClick={close}>
          <XIcon />
        </Button>
      </Header>
      <div ref={list} className="flex min-h-0 flex-1 flex-col-reverse overflow-y-auto">
        {/* Few replies start at the top. */}
        <div className="mb-auto py-4">
          {first ? (
            <Messages
              entries={entriesOf([first], null)}
              names={names}
              newFrom={null}
              openThread={null}
            />
          ) : messages ? (
            <div className="px-4">
              <Hint>This message was deleted here.</Hint>
            </div>
          ) : null}
          {replies.length > 0 ? (
            <div className="mx-4 mt-3 flex items-center gap-2.5 text-muted-foreground text-xs">
              {replies.length === 1 ? "1 reply" : `${replies.length} replies`}
              <span aria-hidden className="h-px flex-1 bg-border" />
            </div>
          ) : null}
          <Messages
            entries={entriesOf(replies, newFrom)}
            names={names}
            newFrom={newFrom}
            openThread={null}
          />
        </div>
      </div>
      {problem ? (
        <div className="px-4 pb-1.5">
          <Problem>{problem}</Problem>
        </div>
      ) : null}
      <Composer
        person={personId}
        replyTo={root}
        placeholder="Reply"
        disabled={first ? disabled : "You can't reply to a deleted message"}
        onSent={() => {
          setNewFrom(null);
          list.current?.scrollTo({ top: 0 });
        }}
      />
    </section>
  );
}

const isWatched = () => document.visibilityState === "visible" && document.hasFocus();

/** Marks what is on screen as read, and remembers where the unread ones started. */
function useMarkRead(
  messages: readonly Message[],
  setNewFrom: Dispatch<SetStateAction<MessageId | null>>,
) {
  const unread = messages.filter(({ read }) => !read).map(({ id }) => id);
  const list = unread.join();
  useEffect(() => {
    const ids = list === "" ? [] : (list.split(",") as MessageId[]);
    const [first] = ids;
    if (!first) return;
    setNewFrom((before) => before ?? first);
    const mark = () => {
      if (isWatched()) void say.heard(ids).catch(() => undefined);
    };
    mark();
    window.addEventListener("focus", mark);
    document.addEventListener("visibilitychange", mark);
    return () => {
      window.removeEventListener("focus", mark);
      document.removeEventListener("visibilitychange", mark);
    };
  }, [list, setNewFrom]);
}

function More({
  id,
  name,
  empty,
  leave,
}: {
  id: string;
  name: string;
  empty: boolean;
  leave: () => void;
}) {
  const [asked, setAsked] = useState(false);
  const { busy, problem, run } = useAction();
  return (
    <>
      <Menu>
        <MenuTrigger
          render={<Button size="icon-sm" variant="ghost" aria-label="Conversation options" />}
        >
          <EllipsisIcon />
        </MenuTrigger>
        <MenuPopup align="end">
          <MenuItem variant="destructive" disabled={empty} onClick={() => setAsked(true)}>
            Delete conversation…
          </MenuItem>
        </MenuPopup>
      </Menu>
      <AlertDialog open={asked} onOpenChange={setAsked}>
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete your messages with {name}?</AlertDialogTitle>
            <AlertDialogDescription>
              They are deleted on this device. {name} and your other devices keep their copies.
              Messages that were still waiting are not sent.
            </AlertDialogDescription>
            <Problem>{problem}</Problem>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>Cancel</AlertDialogClose>
            <Button
              variant="destructive"
              disabled={busy}
              onClick={() =>
                void run(() => say.end(toPersonId(id))).then((done) => {
                  if (!done) return;
                  setAsked(false);
                  leave();
                })
              }
            >
              Delete
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </>
  );
}
