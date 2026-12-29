import type {
  EnvironmentId,
  LivePeer,
  LivePoint,
  LiveServerMessage,
  ProjectId,
  ThreadId,
} from "@t3tools/contracts";
import { EyeOffIcon, MousePointer2Icon, RadioIcon, XIcon } from "lucide-react";
import {
  Fragment,
  lazy,
  Suspense,
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useLayoutEffect,
  useState,
  useSyncExternalStore,
} from "react";
import { createPortal } from "react-dom";

import { Button } from "../components/ui/button";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../components/ui/popover";
import { Switch } from "../components/ui/switch";
import { useDelayedStatus } from "../hooks/useDelayedStatus";
import { useOwnerWindow } from "../lib/ownerWindow";
import { cn } from "../lib/utils";
import { useQuietThreadShell } from "../state/entities";
import {
  useEnvironmentConnected,
  useEnvironmentHttpBaseUrl,
  usePrimaryEnvironmentId,
} from "../state/environments";
import { liveSocketUrl } from "./access";
import { OthersActivity } from "./activity/OthersActivity";
import { CatchUp } from "./catchup/CatchUp";
import { Initial } from "./Initial";
import { readLinks, useLinks } from "./links";
import { sees } from "./people/seen";
import { LivePointers } from "./LivePointers";
import { byName, type DraftChange, LiveSession, type Lost, typingSession } from "./liveSession";

const Whiteboard = lazy(() =>
  import("./Whiteboard").then(({ Whiteboard }) => ({ default: Whiteboard })),
);

type Props = {
  environment: EnvironmentId;
  thread: ThreadId;
  project: ProjectId;
  root: RefObject<HTMLElement | null>;
  status: RefObject<HTMLElement | null>;
  draft: RefObject<DraftChange | null>;
};

const HIDE = "hyperlattice.hide-presence";
/** A shorter break is over before anyone could read about it. */
const SLOW_MS = 1000;

export function LiveChat({ environment, thread, project, root, status, draft }: Props) {
  const [lane, setLane] = useState<HTMLElement | null>(null);
  useEffect(() => {
    setLane(status.current);
  }, [status]);
  return (
    <>
      <CatchUp environment={environment} thread={thread} root={root} lane={lane} />
      <OthersActivity environment={environment} thread={thread} project={project} lane={lane} />
      <Presence environment={environment} thread={thread} root={root} lane={lane} draft={draft} />
    </>
  );
}

type Placed = Omit<Props, "project" | "status"> & { lane: HTMLElement | null };

function Presence({ environment, thread, root, lane, draft }: Placed) {
  const { links } = useLinks();
  const local = usePrimaryEnvironmentId() === environment;
  const online = useEnvironmentConnected(environment);
  const url = useEnvironmentHttpBaseUrl(environment);
  const doc = useOwnerWindow().document;
  const [hidden, setHidden] = useState(doc.hidden);
  useEffect(() => {
    const changed = () => setHidden(doc.hidden);
    doc.addEventListener("visibilitychange", changed);
    return () => doc.removeEventListener("visibilitychange", changed);
  }, [doc]);
  const shell = useQuietThreadShell(
    local ? { environmentId: environment, threadId: thread } : null,
  );
  // A device that is offline has no address, and the room must outlive a short break.
  const [origin, setOrigin] = useState<string | null>(null);
  const current = url && online ? new URL(url).origin : origin;
  if (current !== origin) setOrigin(current);
  if (!links || links.paused || !current) return null;
  const link = links.devices.find((item) => item.origin === current && item.gets !== "none");
  if (!local && !link) return null;
  // Who may open a thread of this computer. Of another device's thread, only that device knows.
  const welcome = links.devices.filter(
    (device) =>
      device.gives === "owner" ||
      (device.gives === "guest" && shell !== null && sees([device], shell)),
  );
  return (
    <Room
      environment={environment}
      thread={thread}
      root={root}
      lane={lane}
      draft={draft}
      name={links.person.name}
      local={local}
      ownOnly={local && !welcome.some(({ gives }) => gives === "guest")}
      alone={local && !welcome.some((device) => device.online)}
      online={online}
      hidden={hidden}
    />
  );
}

/** Whether you know several people with this name. */
const isShared = (name: string) => {
  const known = readLinks()?.devices.filter(({ person }) => person.name === name);
  return new Set(known?.map(({ person }) => person.id)).size > 1;
};

type Point = Extract<LiveServerMessage, { type: "point" }>;

function Room({
  environment,
  thread,
  root,
  lane,
  draft,
  name,
  local,
  ownOnly,
  alone,
  online,
  hidden,
}: Placed & {
  name: string;
  local: boolean;
  ownOnly: boolean;
  /** Whether nobody can join now. Then there is no connection, and nothing to send or measure. */
  alone: boolean;
  /** Whether the thread's device can be reached. */
  online: boolean;
  /** Whether nobody can see this window. */
  hidden: boolean;
}) {
  // It outlives its connections, so whom you follow and who was here stay known.
  const [session] = useState(() => new LiveSession(thread, isShared));
  const { connected, boardReady, reconnecting, peers, leaving, leader, lost } = useSyncExternalStore(
    session.watch,
    session.read,
  );
  const [visible, setVisible] = useState(() => localStorage.getItem(HIDE) !== "1");
  const writers = useSyncExternalStore(session.watch, session.readWriters);
  // Keep the connection after closing the dialog so a solo sketch survives until someone joins.
  const [board, setBoard] = useState<boolean | null>(null);
  const [unseen, setUnseen] = useState(false);
  // Deliberately forget this when leaving the thread, even if the composer saves its draft. Also
  // when the connection breaks: someone else may be there by the time it is back.
  const [shareText, setShareText] = useState(false);
  if (shareText && !connected) setShareText(false);
  const [point, setPoint] = useState<Point | null>(null);
  const [jump, setJump] = useState<LivePoint | null>(null);
  const [open, setOpen] = useState(false);
  const stopFollowing = useCallback(() => session.follow(null), [session]);
  const view = useOwnerWindow();
  // Never hang up on someone who is here, or on someone you follow who may come back.
  const needed = board !== null || !alone || leader !== null || peers.length > 0;
  const wanted = needed && online && !hidden;
  const waiting = reconnecting ? "Reconnecting…" : "Connecting…";
  const slow = useDelayedStatus(
    thread,
    needed && !connected && !hidden ? waiting : null,
    SLOW_MS,
  );
  useLayoutEffect(() => session.setPresence(name, visible), [session, name, visible]);
  useLayoutEffect(() => {
    if (wanted) return session.connect((signal) => liveSocketUrl(environment, signal));
  }, [session, environment, wanted]);
  useEffect(() => {
    view.addEventListener("online", session.wake);
    return () => view.removeEventListener("online", session.wake);
  }, [session, view]);
  useLayoutEffect(() => {
    if (!connected || !visible) return;
    const typing = typingSession(session.send, shareText);
    draft.current = typing.change;
    view.addEventListener("blur", typing.clear);
    return () => {
      draft.current = null;
      typing.clear();
      view.removeEventListener("blur", typing.clear);
    };
  }, [session, connected, visible, shareText, view, draft]);
  useEffect(
    () =>
      session.subscribe((event) => {
        if (event.type === "point") setPoint(event);
        if (event.type === "board" && event.edit.tool === "start" && !board) setUnseen(true);
      }),
    [session, board],
  );
  useEffect(() => {
    if (!point) return;
    const timer = setTimeout(() => setPoint(null), 12_000);
    return () => clearTimeout(timer);
  }, [point]);

  const changeVisible = (next: boolean) => {
    setVisible(next);
    setShareText(false);
    localStorage.setItem(HIDE, next ? "0" : "1");
  };
  const faces = [...peers, ...leaving].sort(byName);
  const others = faces.length;
  const label = slow ?? (!visible ? "Hidden" : shareText ? "Sharing draft" : "Live");

  return (
    <>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          aria-label={`Live collaboration, ${label}, ${others === 0 ? "no one else" : others === 1 ? "1 other" : `${others} others`} here`}
          title="Live collaboration"
          className={cn(
            "inline-flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-full px-2 text-xs text-muted-foreground outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring [-webkit-app-region:no-drag]",
            shareText && "bg-warning-surface text-warning-foreground",
          )}
        >
          {faces.length ? (
            <span className="flex -space-x-1.5">
              {faces.slice(0, 3).map((peer) => (
                <Initial
                  key={peer.id}
                  name={peer.name}
                  className="size-5 rounded-full bg-background ring-1 ring-background"
                />
              ))}
              {faces.length > 3 && <span className="ps-2.5">+{faces.length - 3}</span>}
            </span>
          ) : !visible ? (
            <EyeOffIcon className="size-3.5" />
          ) : (
            <RadioIcon className={cn("size-3.5", connected && "text-success")} />
          )}
          <span className={shareText ? "" : "max-sm:hidden"}>{label}</span>
          {unseen && <span aria-label="New drawing" className="size-2 rounded-full bg-primary" />}
        </PopoverTrigger>
        <PopoverPopup align="end" width="md">
          <PopoverTitle>Live in this thread</PopoverTitle>
          <p className="mt-1 text-xs text-muted-foreground">
            {ownOnly
              ? "Only your own devices can join this project."
              : "Linked people with access to this project can join."}
          </p>
          <div className="my-3 space-y-1 border-y py-2">
            {others === 0 && (
              <p className="py-1 text-sm text-muted-foreground">
                {connected
                  ? "No one else here yet"
                  : needed
                    ? `${reconnecting ? "Reconnecting" : "Connecting"} to this device…`
                    : "No linked device with access is online"}
              </p>
            )}
            {faces.map((peer) => {
              const followed = leader?.peer.id === peer.id;
              return (
                <div key={peer.id} className="flex min-h-7 items-center gap-2 text-sm">
                  <Initial name={peer.name} className="size-6 shrink-0 rounded-full" />
                  <bdi className="min-w-0 flex-1 truncate" title={peer.name}>
                    {peer.name}
                  </bdi>
                  {/* Two people can have one name. */}
                  {peer.owner && (
                    <span className="shrink-0 text-xs text-muted-foreground">
                      {local ? "Your device" : "Owner"}
                    </span>
                  )}
                  {peers.includes(peer) ? (
                    <Button
                      size="compact"
                      variant="secondary"
                      aria-label={`${followed ? "Stop following" : "Follow"} ${peer.name}`}
                      onClick={() => {
                        session.follow(followed ? null : peer.id);
                        setOpen(false);
                      }}
                    >
                      {followed ? "Stop following" : "Follow"}
                    </Button>
                  ) : (
                    <span className="shrink-0 text-xs text-muted-foreground">
                      {connected ? "Just left" : "Reconnecting…"}
                    </span>
                  )}
                </div>
              );
            })}
          </div>
          <Button
            variant="secondary"
            className="mb-3 w-full"
            onClick={() => {
              setOpen(false);
              setUnseen(false);
              setBoard(true);
            }}
          >
            {unseen ? "View new drawing" : "Open shared whiteboard"}
          </Button>
          <label className="flex cursor-pointer items-center justify-between gap-2 text-sm">
            Show my cursor and typing status
            <Switch size="sm" checked={visible} onCheckedChange={changeVisible} />
          </label>
          <label className="mt-3 flex cursor-pointer items-center justify-between gap-2 text-sm">
            Share my draft in this thread
            <Switch
              size="sm"
              checked={shareText}
              disabled={!visible || !connected}
              onCheckedChange={setShareText}
            />
          </label>
          <p className="mt-1 text-xs text-muted-foreground">
            Includes unsent words and pastes while you type. Turns off when you leave or lose the
            connection. Drafts over 2,000 characters stay private.
          </p>
          <p className="mt-3 flex items-center gap-1.5 text-xs text-muted-foreground">
            <MousePointer2Icon className="size-3.5 shrink-0" /> Alt-click a message to point it out.
          </p>
        </PopoverPopup>
      </Popover>
      {board && (
        <Suspense fallback={<span role="status">Opening whiteboard…</span>}>
          <Whiteboard
            session={session}
            ready={boardReady}
            connected={connected && online}
            visible={visible}
            peers={peers}
            close={() => setBoard(false)}
          />
        </Suspense>
      )}
      <LivePointers
        root={root}
        peers={peers}
        send={session.send}
        subscribe={session.subscribe}
        following={leader?.here ? leader.peer.id : null}
        waiting={leader?.here === false}
        stopFollowing={stopFollowing}
        jump={jump}
        visible={visible && connected}
      />
      {lane &&
        (leader || lost || point || writers.length > 0 || shareText) &&
        createPortal(
          <div className="mx-1 mb-1.5 max-h-[24vh] space-y-1.5 overflow-y-auto rounded-xl border border-border/70 bg-popover px-3 py-2 text-xs text-popover-foreground shadow-sm">
            {shareText && (
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium text-warning-foreground">
                  Sharing your unsent draft
                </span>
                <Button size="micro" variant="secondary" onClick={() => setShareText(false)}>
                  Stop sharing
                </Button>
              </div>
            )}
            {leader && (
              <div className="flex items-center justify-between gap-2">
                <span className="truncate">
                  {leader.here ? (
                    <>
                      Following <bdi>{leader.peer.name}</bdi>
                    </>
                  ) : connected ? (
                    <>
                      Waiting for <bdi>{leader.peer.name}</bdi> to come back
                    </>
                  ) : (
                    <>
                      Reconnecting to follow <bdi>{leader.peer.name}</bdi>
                    </>
                  )}
                </span>
                <Button size="micro" variant="secondary" onClick={stopFollowing}>
                  Stop following
                </Button>
              </div>
            )}
            {lost && (
              <div role="status" className="flex items-center justify-between gap-2">
                <span className="min-w-0 [overflow-wrap:anywhere]">
                  {lost.why === "left" ? (
                    <>
                      <bdi>{lost.name}</bdi> left, so you stopped following.
                    </>
                  ) : (
                    <>
                      You stopped following: more than one person may be called{" "}
                      <bdi>{lost.name}</bdi>.
                    </>
                  )}
                </span>
                <Button
                  size="icon-micro"
                  variant="ghost"
                  aria-label="Dismiss"
                  onClick={stopFollowing}
                >
                  <XIcon />
                </Button>
              </div>
            )}
            {point && (
              <div className="flex items-center gap-2">
                <span className="min-w-0 flex-1 truncate">
                  <bdi>{point.name}</bdi> pointed to a message{point.note && ` · ${point.note}`}
                </span>
                <Button
                  size="micro"
                  onClick={() => {
                    stopFollowing();
                    setJump(point.at);
                    setPoint(null);
                  }}
                >
                  Jump
                </Button>
                <Button
                  size="icon-micro"
                  variant="ghost"
                  aria-label="Dismiss"
                  onClick={() => setPoint(null)}
                >
                  <XIcon />
                </Button>
              </div>
            )}
            {writers.map((peer) => (
              <Typing key={peer.id} peer={peer} />
            ))}
          </div>,
          lane,
        )}
    </>
  );
}

function Typing({ peer }: { peer: LivePeer }) {
  const draft = peer.typing?.draft;
  return (
    <div className="flex items-start gap-2">
      <Initial name={peer.name} className="size-4 shrink-0 rounded-full" />
      <div className="min-w-0 flex-1">
        <span className="text-muted-foreground">
          <bdi>{peer.name}</bdi> is typing{draft ? "" : "…"}
        </span>
        {draft && (
          <div dir="auto" className="mt-0.5 whitespace-pre-wrap [overflow-wrap:anywhere]">
            {draft.text.slice(0, draft.caret)}
            <span aria-hidden className="border-s-2 border-primary" />
            {draft.text.slice(draft.caret)}
          </div>
        )}
      </div>
    </div>
  );
}
