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
import { useLinks } from "./links";
import { viewersOf } from "./people/seen";
import { LivePointers } from "./LivePointers";
import { type DraftChange, LiveSession, typingSession } from "./liveSession";

type Props = {
  environment: EnvironmentId;
  thread: ThreadId;
  project: ProjectId;
  root: RefObject<HTMLElement | null>;
  status: RefObject<HTMLElement | null>;
  draft: RefObject<DraftChange | null>;
};

const HIDE = "hyperlattice.hide-presence";

export function LiveChat(props: Props) {
  const { environment, thread, project, status } = props;
  const [lane, setLane] = useState<HTMLElement | null>(null);
  useEffect(() => {
    setLane(status.current);
  }, [status]);
  return (
    <>
      <CatchUp environment={environment} thread={thread} root={props.root} lane={lane} />
      <OthersActivity environment={environment} thread={thread} project={project} lane={lane} />
      <Presence {...props} lane={lane} />
    </>
  );
}

type Placed = Omit<Props, "status"> & { lane: HTMLElement | null };

function Presence({ status: _status, ...props }: Props & { lane: HTMLElement | null }) {
  const { links } = useLinks();
  const local = usePrimaryEnvironmentId() === props.environment;
  const online = useEnvironmentConnected(props.environment);
  const url = useEnvironmentHttpBaseUrl(props.environment);
  const doc = useOwnerWindow().document;
  const [hidden, setHidden] = useState(doc.hidden);
  useEffect(() => {
    const changed = () => setHidden(doc.hidden);
    doc.addEventListener("visibilitychange", changed);
    return () => doc.removeEventListener("visibilitychange", changed);
  }, [doc]);
  const shell = useQuietThreadShell(
    local ? { environmentId: props.environment, threadId: props.thread } : null,
  );
  const watched = shell !== null && viewersOf(links, shell).length > 0;
  // A device that is offline has no address, and the room must outlive a short break.
  const [origin, setOrigin] = useState<string | null>(null);
  const current = url && online ? new URL(url).origin : origin;
  if (current !== origin) setOrigin(current);
  if (!links || links.paused || !current) return null;
  const link = links.devices.find((item) => item.origin === current && item.gets !== "none");
  if (!local && !link) return null;
  const people = new Map(links.devices.map(({ person }) => [person.id, person.name]));
  return (
    <Room
      {...props}
      name={links.person.name}
      names={[...people.values()]}
      ownOnly={local && !watched}
      active={online && !hidden}
    />
  );
}

type Point = Extract<LiveServerMessage, { type: "point" }>;

function Room({
  environment,
  thread,
  root,
  lane,
  draft,
  name,
  names,
  ownOnly,
  active,
}: Placed & {
  name: string;
  /** What everyone you know is called. */
  names: readonly string[];
  ownOnly: boolean;
  /** Whether to be connected. Whom you follow and who was here stay known without it. */
  active: boolean;
}) {
  const [session] = useState(() => new LiveSession(thread));
  const { connected, reconnecting, peers, leaving, leader, lost } = useSyncExternalStore(
    session.watch,
    session.read,
  );
  const [visible, setVisible] = useState(() => localStorage.getItem(HIDE) !== "1");
  // Deliberately forget this when leaving the thread, even if the composer saves its draft.
  const [shareText, setShareText] = useState(false);
  const [point, setPoint] = useState<Point | null>(null);
  const [jump, setJump] = useState<LivePoint | null>(null);
  const [open, setOpen] = useState(false);
  const stopFollowing = useCallback(() => session.follow(null), [session]);
  const view = useOwnerWindow();
  useLayoutEffect(() => session.setPresence(name, visible), [session, name, visible]);
  useLayoutEffect(() => {
    session.sharesName = (peer) => names.filter((known) => known === peer).length > 1;
  }, [session, names]);
  useLayoutEffect(() => {
    if (!active) return;
    const stop = session.connect((signal) => liveSocketUrl(environment, signal));
    return () => {
      stop();
      setShareText(false);
    };
  }, [session, environment, active]);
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
      }),
    [session],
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
  const writers = peers.filter((peer) => peer.typing !== null);
  // By name, so that nobody changes places when they reconnect.
  const faces = [...peers, ...leaving].sort((a, b) => a.name.localeCompare(b.name));
  const label = !connected
    ? reconnecting
      ? "Reconnecting…"
      : "Connecting…"
    : !visible
      ? "Hidden"
      : shareText
        ? "Sharing draft"
        : "Live";

  return (
    <>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          aria-label={`Live collaboration, ${label}, ${faces.length} others here`}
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
        </PopoverTrigger>
        <PopoverPopup align="end" width="md">
          <PopoverTitle>Live in this thread</PopoverTitle>
          <p className="mt-1 text-xs text-muted-foreground">
            {ownOnly
              ? "Only your own devices can join this project."
              : "Linked people with access to this project can join."}
          </p>
          <div className="my-3 space-y-1 border-y py-2">
            {peers.length === 0 && (
              <p className="py-1 text-sm text-muted-foreground">
                {connected
                  ? "No one else here yet"
                  : `${reconnecting ? "Reconnecting" : "Connecting"} to this device…`}
              </p>
            )}
            {peers.map((peer) => (
              <div key={peer.id} className="flex items-center gap-2 text-sm">
                <Initial name={peer.name} className="size-6 rounded-full" />
                <bdi className="min-w-0 flex-1 truncate">{peer.name}</bdi>
                <Button
                  size="compact"
                  variant="secondary"
                  onClick={() => {
                    session.follow(leader?.peer.id === peer.id ? null : peer.id);
                    setOpen(false);
                  }}
                >
                  {leader?.peer.id === peer.id ? "Stop following" : "Follow"}
                </Button>
              </div>
            ))}
          </div>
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
            Includes unsent words and pastes while you type. Turns off when you leave. Drafts over
            2,000 characters stay private.
          </p>
          <p className="mt-3 flex items-center gap-1.5 text-xs text-muted-foreground">
            <MousePointer2Icon className="size-3.5 shrink-0" /> Alt-click a message to point it out.
          </p>
        </PopoverPopup>
      </Popover>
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
