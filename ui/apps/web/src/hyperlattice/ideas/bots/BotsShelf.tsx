import { DndContext, MouseSensor, useSensor, useSensors } from "@dnd-kit/core";
import { horizontalListSortingStrategy, SortableContext, useSortable } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { EnvironmentId, ScopedThreadRef, ThreadId } from "@t3tools/contracts";
import { useNavigate } from "@tanstack/react-router";
import { ChevronLeftIcon, ChevronRightIcon, EllipsisIcon } from "lucide-react";
import {
  memo,
  type ReactNode,
  useCallback,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import { Button } from "../../../components/ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Input } from "../../../components/ui/input";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../../../components/ui/menu";
import { SharedTooltipTrigger } from "../../../components/ui/shared-tooltip";
import { cn } from "../../../lib/utils";
import { useQuietThreadShells } from "../../../state/entities";
import { buildThreadRouteParams } from "../../../threadRoutes";
import { isEstimated, progressPhase, progressTooltip } from "../progress/progress";
import { useDisplayedProgress } from "../progress/useProgressDisplay";
import {
  type Bot,
  type BotFace,
  botNeedsYou,
  botProgress,
  botThreadKey,
  faceOf,
  listBots,
  moveBot,
  parseBotThreadKey,
  renameBot,
  subscribeBots,
  unpinBot,
} from "./bots";

const EMPTY: readonly Bot[] = [];

function useBots(): readonly Bot[] {
  return useSyncExternalStore(subscribeBots, listBots, () => EMPTY);
}

function indexThreads(
  threads: readonly EnvironmentThreadShell[],
): Map<string, EnvironmentThreadShell> {
  const found = new Map<string, EnvironmentThreadShell>();
  for (const thread of threads) {
    if (thread.archivedAt != null || thread.deletedAt != null) continue;
    found.set(botThreadKey(thread.environmentId, thread.id), thread);
  }
  return found;
}

function FaceMark({ face, name }: { face: BotFace; name: string }) {
  if ("emoji" in face) {
    return (
      <span
        aria-hidden
        className="flex size-10 items-center justify-center rounded-[28%] bg-sidebar-accent text-xl leading-none"
      >
        {face.emoji}
      </span>
    );
  }
  const fill = `oklch(0.72 0.12 ${face.hue})`;
  const ink = `oklch(0.28 0.06 ${face.hue})`;
  return (
    <svg viewBox="0 0 64 64" aria-hidden className="size-10" role="img">
      <title>{name}</title>
      {face.shape === "circle" ? <circle cx="32" cy="32" r="28" fill={fill} /> : null}
      {face.shape === "square" ? <rect x="6" y="6" width="52" height="52" rx="14" fill={fill} /> : null}
      {face.shape === "diamond" ? (
        <polygon points="32,4 60,32 32,60 4,32" fill={fill} />
      ) : null}
      {face.shape === "hex" ? (
        <polygon points="32,4 58,18 58,46 32,60 6,46 6,18" fill={fill} />
      ) : null}
      {face.shape === "drop" ? (
        <path d="M32 6 C48 6 58 22 58 36 C58 50 46 58 32 58 C18 58 6 50 6 36 C6 22 16 6 32 6 Z" fill={fill} />
      ) : null}
      <circle cx="24" cy="30" r="4.5" fill={ink} />
      <circle cx="40" cy="30" r="4.5" fill={ink} />
    </svg>
  );
}

function ProgressRing({ percent }: { percent: number }) {
  const radius = 22;
  const circ = 2 * Math.PI * radius;
  const drawn = (percent / 100) * circ;
  return (
    <svg viewBox="0 0 52 52" aria-hidden className="pointer-events-none absolute inset-0 size-full">
      <circle
        cx="26"
        cy="26"
        r={radius}
        fill="none"
        className="stroke-sidebar-border"
        strokeWidth="3"
      />
      <circle
        cx="26"
        cy="26"
        r={radius}
        fill="none"
        className="stroke-violet-500"
        strokeWidth="3"
        strokeLinecap="round"
        strokeDasharray={`${drawn} ${circ}`}
        transform="rotate(-90 26 26)"
      />
    </svg>
  );
}

export type BotsShelfProps = {
  /** Limits the shelf to these threads. Omit to show all pins with live status. */
  threads?: readonly EnvironmentThreadShell[];
  /** Optional 0–100 progress by bot thread key. */
  progress?:
    | Readonly<Record<string, number | undefined>>
    | ((threadKey: string) => number | undefined);
  /** Opens the thread. Defaults to the thread route. */
  onOpen?: (ref: ScopedThreadRef) => void;
  className?: string;
};

/** Compact sidebar shelf of bot faces. A badge marks a bot that needs you. */
export function BotsShelf(props: BotsShelfProps) {
  const bots = useBots();
  if (bots.length === 0) return null;
  return props.threads !== undefined ? (
    <BotList {...props} bots={bots} threads={props.threads} scoped />
  ) : (
    <LiveBotList {...props} bots={bots} />
  );
}

type BotListProps = BotsShelfProps & { bots: readonly Bot[] };

function LiveBotList(props: BotListProps) {
  const threads = useQuietThreadShells();
  return <BotList {...props} threads={threads} />;
}

type BotPositionProps = {
  bot: Bot;
  title: string;
  index: number;
  keys: string[];
};

const FACE_EMOJI = [
  ["Robot", "🤖"],
  ["Alien", "👾"],
  ["Fox", "🦊"],
  ["Octopus", "🐙"],
  ["Rocket", "🚀"],
] as const;

function FacePicker({
  bot,
  face,
  onChange,
}: {
  bot: Bot;
  face: BotFace;
  onChange: (face: BotFace) => void;
}) {
  const generated = faceOf(bot.threadKey);
  const choices: [string, BotFace][] = [["Generated default", generated]];
  for (const [label, emoji] of FACE_EMOJI) choices.push([label, { emoji }]);
  const matches = (a: BotFace, b: BotFace) =>
    "emoji" in a
      ? "emoji" in b && a.emoji === b.emoji
      : "shape" in b && a.shape === b.shape && a.hue === b.hue;
  if (!choices.some(([, option]) => matches(option, bot.face))) {
    choices.push(["Saved face", bot.face]);
  }
  return (
    <fieldset>
      <legend className="mb-2 text-sm font-medium">Bot face</legend>
      <div className="flex flex-wrap gap-2">
        {choices.map(([label, option]) => (
          <label key={label} title={label} className="relative cursor-pointer">
            <input
              type="radio"
              name="face"
              aria-label={label}
              checked={matches(option, face)}
              onChange={() => onChange(option)}
              className="peer sr-only"
            />
            <span className="block rounded-xl peer-checked:ring-2 peer-checked:ring-primary peer-focus-visible:outline-2 peer-focus-visible:outline-offset-4 peer-focus-visible:outline-ring">
              <FaceMark face={option} name={label} />
            </span>
          </label>
        ))}
      </div>
      <button
        type="button"
        className="mt-3 text-xs text-muted-foreground underline underline-offset-2 hover:text-foreground"
        onClick={() => onChange(generated)}
      >
        Reset to generated face
      </button>
    </fieldset>
  );
}

const BotActions = memo(function BotActions({ bot, title, index, keys }: BotPositionProps) {
  const [draftFace, setDraftFace] = useState<BotFace | null>(null);
  const key = bot.threadKey;
  return (
    <>
      <Menu>
        <MenuTrigger
          aria-label={`Manage ${title}`}
          title="Manage bot"
          className="absolute top-0 -left-1 flex size-5 cursor-pointer items-center justify-center rounded-full border bg-sidebar text-muted-foreground hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring pointer-fine:opacity-0 pointer-fine:group-hover/bot:opacity-100 pointer-fine:group-focus-within/bot:opacity-100 pointer-fine:data-popup-open:opacity-100"
        >
          <EllipsisIcon className="size-3.5" />
        </MenuTrigger>
        <MenuPopup align="start">
          <MenuItem onClick={() => setDraftFace(bot.face)}>Edit bot...</MenuItem>
          {keys.length > 1 ? (
            <>
              <MenuSeparator />
              <MenuItem disabled={index === 0} onClick={() => moveBot(key, "first", keys)}>
                Move to front
              </MenuItem>
              <MenuItem disabled={index === 0} onClick={() => moveBot(key, "left", keys)}>
                Move left
              </MenuItem>
              <MenuItem
                disabled={index === keys.length - 1}
                onClick={() => moveBot(key, "right", keys)}
              >
                Move right
              </MenuItem>
            </>
          ) : null}
          <MenuSeparator />
          <MenuItem onClick={() => unpinBot(key)}>Remove from shelf</MenuItem>
        </MenuPopup>
      </Menu>
      {draftFace ? (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setDraftFace(null);
          }}
        >
          <DialogPopup className="max-w-sm">
            <form
              onSubmit={(event) => {
                event.preventDefault();
                const nickname = new FormData(event.currentTarget).get("nickname");
                renameBot(key, String(nickname ?? ""), draftFace);
                setDraftFace(null);
              }}
            >
              <DialogHeader>
                <DialogTitle>Edit bot</DialogTitle>
                <DialogDescription>
                  Leave the nickname blank to use the thread title. Changes stay on this device.
                </DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <div className="flex items-center gap-3">
                  <span className="shrink-0">
                    <FaceMark face={draftFace} name={title} />
                  </span>
                  <Input
                    name="nickname"
                    aria-label="Bot nickname"
                    placeholder="Use thread title"
                    defaultValue={bot.customName ?? ""}
                    onFocus={(event) => event.currentTarget.select()}
                  />
                </div>
                <FacePicker bot={bot} face={draftFace} onChange={setDraftFace} />
              </DialogPanel>
              <DialogFooter>
                <Button type="button" variant="outline" onClick={() => setDraftFace(null)}>
                  Cancel
                </Button>
                <Button type="submit">Save</Button>
              </DialogFooter>
            </form>
          </DialogPopup>
        </Dialog>
      ) : null}
    </>
  );
});

function revealTile(target: Element) {
  target.closest("[data-bot-tile]")?.scrollIntoView({ block: "nearest", inline: "nearest" });
}

function BotStrip({ children, className }: { children: ReactNode; className: string | undefined }) {
  const shelf = useRef<HTMLElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const row = useRef<HTMLDivElement>(null);
  const [overflow, setOverflow] = useState(false);
  const [left, setLeft] = useState(false);
  const [right, setRight] = useState(false);

  const updateEdges = useCallback(() => {
    const element = viewport.current;
    if (!element) return;
    setLeft(element.scrollLeft > 1);
    setRight(element.scrollLeft + element.clientWidth < element.scrollWidth - 1);
  }, []);

  useLayoutEffect(() => {
    const container = shelf.current;
    const content = row.current;
    const scroller = viewport.current;
    if (!container || !content || !scroller) return;
    const measure = () => {
      // Compare with the full shelf so the controls never keep themselves visible.
      setOverflow(content.offsetWidth > container.clientWidth);
      updateEdges();
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(container);
    observer.observe(content);
    observer.observe(scroller);
    return () => observer.disconnect();
  }, [updateEdges]);

  function page(direction: number) {
    const element = viewport.current;
    if (element) element.scrollBy({ left: direction * element.clientWidth * 0.8 });
  }

  const controlClass =
    "flex w-5 shrink-0 cursor-pointer items-center justify-center rounded text-muted-foreground hover:bg-sidebar-row-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-25";
  return (
    <nav ref={shelf} aria-label="Bots" className={cn("flex min-w-0 shrink-0", className)}>
      {overflow ? (
        <button
          type="button"
          aria-label="Scroll bots left"
          disabled={!left}
          className={controlClass}
          onClick={() => page(-1)}
        >
          <ChevronLeftIcon className="size-4" />
        </button>
      ) : null}
      <div
        ref={viewport}
        className="min-w-0 flex-1 overflow-x-auto"
        onScroll={updateEdges}
        onFocus={(event) => {
          // Leave the row stationary during mouse drag activation and touch scrolling.
          const target = event.target;
          if (!event.currentTarget.contains(target) || !target.matches(":focus-visible")) return;
          revealTile(target);
        }}
        onKeyDown={(event) => {
          if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey)
            return;
          const target = event.target;
          if (!(target instanceof HTMLButtonElement) || !target.hasAttribute("data-bot-launch")) {
            return;
          }
          if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
          const buttons = Array.from(
            event.currentTarget.querySelectorAll<HTMLButtonElement>("[data-bot-launch]"),
          );
          const index = buttons.indexOf(target);
          if (index < 0) return;
          event.preventDefault();
          let next = index;
          if (event.key === "Home") next = 0;
          if (event.key === "End") next = buttons.length - 1;
          if (event.key === "ArrowLeft") next--;
          if (event.key === "ArrowRight") next++;
          const destination = buttons[next] ?? target;
          if (destination === target) {
            revealTile(target);
          } else {
            destination.focus({ preventScroll: true });
          }
        }}
      >
        <div ref={row} className="flex w-max gap-2 px-(--sidebar-content-inset) py-1.5">
          {children}
        </div>
      </div>
      {overflow ? (
        <button
          type="button"
          aria-label="Scroll bots right"
          disabled={!right}
          className={controlClass}
          onClick={() => page(1)}
        >
          <ChevronRightIcon className="size-4" />
        </button>
      ) : null}
    </nav>
  );
}

function BotList({
  bots: savedBots,
  scoped = false,
  threads,
  progress,
  onOpen,
  className,
}: BotListProps & { threads: readonly EnvironmentThreadShell[]; scoped?: boolean }) {
  // MouseSensor leaves touch scrolling native and captures clicks after activation.
  const sensors = useSensors(useSensor(MouseSensor, { activationConstraint: { distance: 6 } }));
  const navigate = useNavigate();
  const shells = useMemo(() => indexThreads(threads), [threads]);
  const bots = useMemo(
    () => (scoped ? savedBots.filter((bot) => shells.has(bot.threadKey)) : savedBots),
    [savedBots, scoped, shells],
  );
  const keys = useMemo(() => bots.map((bot) => bot.threadKey), [bots]);

  const open = useCallback(
    (bot: Bot) => {
      const parsed = parseBotThreadKey(bot.threadKey);
      if (!parsed) return;
      const ref = scopeThreadRef(parsed.environmentId as EnvironmentId, parsed.threadId as ThreadId);
      if (onOpen) {
        onOpen(ref);
        return;
      }
      void navigate({
        to: "/$environmentId/$threadId",
        params: buildThreadRouteParams(ref),
      });
    },
    [navigate, onOpen],
  );

  if (bots.length === 0) return null;
  return (
    <DndContext
      sensors={sensors}
      onDragEnd={({ active, over }) => {
        if (over && active.id !== over.id) {
          moveBot(String(active.id), { over: String(over.id) }, keys);
        }
      }}
    >
      <SortableContext items={keys} strategy={horizontalListSortingStrategy}>
        <BotStrip className={className}>
          {bots.map((bot, index) => {
            const thread = shells.get(bot.threadKey);
            const value =
              typeof progress === "function" ? progress(bot.threadKey) : progress?.[bot.threadKey];
            const title = bot.customName || thread?.title.trim() || bot.name;
            return (
              <BotTile
                key={bot.threadKey}
                bot={bot}
                title={title}
                thread={thread}
                override={progress ? botProgress(value) : undefined}
                index={index}
                keys={keys}
                onOpen={open}
              />
            );
          })}
        </BotStrip>
      </SortableContext>
    </DndContext>
  );
}

const BotTile = memo(function BotTile({
  bot,
  title,
  thread,
  override,
  index,
  keys,
  onOpen,
}: BotPositionProps & {
  thread: EnvironmentThreadShell | undefined;
  override: number | null | undefined;
  onOpen: (bot: Bot) => void;
}) {
  const { setNodeRef, setActivatorNodeRef, listeners, transform, transition, isDragging } =
    useSortable({ id: bot.threadKey, disabled: keys.length < 2 });
  const phase = thread ? progressPhase(thread) : "idle";
  const { progress, percent } = useDisplayedProgress(thread, phase, override);
  const needs = phase === "needs-input" || botNeedsYou(thread);
  const value = percent == null ? "" : `${progress && isEstimated(progress) ? "≈" : ""}${percent}%`;
  let compact = value;
  if (needs) compact = "Needs you";
  else if (progress?.phase === "failed") compact = "Failed";
  else if (progress?.phase === "done") compact = "Done";
  const name = needs && !progress?.needsInput ? `${title} · Needs you` : title;
  const tooltip = progress
    ? progressTooltip(name, progress)
    : value
      ? `${name} · ${value}`
      : name;

  return (
    <div
      ref={setNodeRef}
      data-bot-tile=""
      style={{ transform: CSS.Translate.toString(transform), transition }}
      className={cn(
        "group/bot relative shrink-0 scroll-mx-2",
        isDragging && "z-10 rounded-lg bg-sidebar opacity-70 shadow",
      )}
    >
      <SharedTooltipTrigger
        label={tooltip}
        className="max-w-64 whitespace-pre-line wrap-anywhere"
        render={
          <button
            ref={setActivatorNodeRef}
            data-bot-launch=""
            {...listeners}
            type="button"
            aria-label={tooltip.split("\n", 1)[0]}
            onClick={() => onOpen(bot)}
            className="flex w-16 shrink-0 cursor-pointer flex-col select-none items-center gap-0.5 rounded-lg p-0.5 text-center outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring"
          />
        }
      >
        <span className="relative size-11">
          {percent !== null ? <ProgressRing percent={percent} /> : null}
          <span className="absolute inset-0.5 flex items-center justify-center">
            <FaceMark face={bot.face} name={title} />
          </span>
          {needs ? (
            <span
              aria-hidden
              className="absolute -top-0.5 -right-0.5 size-2.5 rounded-full bg-warning ring-2 ring-sidebar"
            />
          ) : null}
        </span>
        <span className="w-full truncate text-2xs text-sidebar-foreground leading-4">{title}</span>
        {compact ? (
          <span className="w-full truncate text-2xs text-muted-foreground tabular-nums leading-3">
            {compact}
          </span>
        ) : null}
      </SharedTooltipTrigger>
      <BotActions bot={bot} title={title} index={index} keys={keys} />
    </div>
  );
});
