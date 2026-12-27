import { useSortable } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { scopedThreadKey, scopeThreadRef } from "@t3tools/client-runtime/environment";
import type {
  EnvironmentProject,
  EnvironmentThreadShell,
} from "@t3tools/client-runtime/state/shell";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import { resolveThreadActivityTimestamp } from "@t3tools/client-runtime/state/thread-sort";
import { resolveThreadRequest } from "@t3tools/client-runtime/state/thread-status";
import type { ContextMenuSource, ScopedThreadRef } from "@t3tools/contracts";
import { useLocation } from "@tanstack/react-router";
import { ChevronRightIcon } from "lucide-react";
import { type MouseEvent, type ReactNode, useId, useRef, useState } from "react";
import { create } from "zustand";
import { persist } from "zustand/middleware";

import { ProviderInstanceIcon } from "../../components/chat/ProviderInstanceIcon";
import { animateSidebarLayoutChanges, sidebarMarkerId } from "../../components/Sidebar.logic";
import {
  JUMP_HINT_SLOT_CLASS_NAME,
  JumpHintBadge,
  RelativeTimeLabel,
  SIDEBAR_SORTABLE_DRAG_DISABLED,
} from "../../components/sidebar/SidebarThreadRow";
import { contextMenuSourceOf } from "../../contextMenuSource";
import { useNowMinute } from "../../hooks/useNowMinute";
import { cn } from "../../lib/utils";
import type { ProviderInstanceEntry } from "../../providerInstances";
import { AppIcon } from "../apps/AppIcon";
import { sameJson } from "../sameJson";
import { lastRows, rememberRows } from "./lastRows";
import { DAYS, type Machine, type Recent as AppRow, recentIn, type Session } from "./recentThreads";
import { usePoll } from "./usePoll";

const SHOWN = 30;
/** Hyperlattice's own results come first, and must stay in view. */
const FOUND = 5;

/** Whether every thread of Hyperlattice is listed too, with what is snoozed and settled. */
const useEvery = create<{ open: boolean }>()(
  persist((): { open: boolean } => ({ open: false }), { name: "hyperlattice:every-thread" }),
);
/** A browser can't see the other apps, so there it is the only list. */
export const useShowsEvery = () => useEvery((state) => state.open) || !isTauri();

const ask = <T,>(method: string) => invoke<T>("links", { call: { method } });

/** Another app's thread has a `path` here, and Hyperlattice's own has a `thread`. */
type Row = { key: string; time: number } & (
  | { path: string; app: AppRow; thread?: undefined }
  | { path?: undefined; app?: undefined; thread: EnvironmentThreadShell }
);
type RecentRows = ReturnType<typeof useRecent>;

/**
 * What you worked on last, in every app. `found` only has other apps' threads: the sidebar finds
 * its own, with what was said in them.
 */
export function useRecent(
  query: string,
  /** Hyperlattice's own that are not pinned, snoozed or settled. */
  threads: readonly EnvironmentThreadShell[],
  /** The key of the one on screen. */
  routeKey: string | null,
) {
  const href = useLocation({ select: (location) => location.href });
  const [all, setAll] = useState(false);
  const { data, error } = usePoll<AppRow[]>(async (before) => {
    const [found, machines, own] = await Promise.all([
      ask<Session[]>("threads"),
      ask<Machine[]>("machines"),
      // A daemon that still runs from before an update doesn't know this.
      ask<string[]>("own_sessions").catch(() => []),
    ]);
    const rows = recentIn(found, machines, own);
    if (before && sameJson(before, rows)) return before;
    rememberRows(rows, machines);
    return rows;
  }, 5000);
  // Shown until the first answer, so that the list doesn't jump into place.
  const [last] = useState(lastRows);
  const oldest = Date.parse(useNowMinute()) - DAYS * 24 * 60 * 60 * 1000;

  const rows: Row[] = [];
  if (isTauri()) {
    for (const app of data ?? (error ? [] : last)) {
      rows.push({ key: app.key, time: Date.parse(app.at), path: app.path, app });
    }
    for (const thread of threads) {
      const time = Date.parse(resolveThreadActivityTimestamp(thread) ?? "");
      if (!(time >= oldest)) continue;
      const key = scopedThreadKey(scopeThreadRef(thread.environmentId, thread.id));
      rows.push({ key, time, thread });
    }
    rows.sort((a, b) => b.time - a.time);
  }
  const words = query.trim().toLowerCase();
  const fits = ({ app }: Row) =>
    app !== undefined && `${app.title} ${app.app} ${app.place}`.toLowerCase().includes(words);
  return {
    rows: all ? rows : rows.slice(0, SHOWN),
    found: words ? rows.filter(fits).slice(0, FOUND) : [],
    count: rows.length,
    current: rows.find(({ key, path }) => path === href || key === routeKey)?.key ?? null,
    known: data !== undefined,
    error,
    all,
    setAll,
  };
}

type Agent = Pick<
  ProviderInstanceEntry,
  "displayName" | "driverKind" | "accentColor" | "acpRegistryAgentId" | "acpRegistryIconUrl"
>;
type Rename = {
  key: string;
  title: string;
  onChange: (title: string) => void;
  onCommit: (thread: ScopedThreadRef, title: string) => void;
  onCancel: () => void;
};

export function Recent({
  recent: { rows, count, current, known, error, all, setAll },
  projects,
  projectNames,
  agents,
  jumpLabels,
  rename,
  onOpen,
  onOpenApp,
  onMenu,
}: {
  recent: RecentRows;
  projects: ReadonlyMap<string, EnvironmentProject>;
  projectNames: ReadonlyMap<string, string>;
  agents: ReadonlyMap<string, ReadonlyMap<string, Agent>>;
  /** The shortcuts to show now, by the keys of rows. */
  jumpLabels: ReadonlyMap<string, string> | null;
  /** The one whose title is being changed here. */
  rename: Rename | null;
  onOpen: (thread: ScopedThreadRef) => void;
  onOpenApp: (path: string) => void;
  onMenu: (
    thread: ScopedThreadRef,
    at: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
}) {
  const every = useEvery((state) => state.open);
  const heading = useId();
  if (!isTauri()) return null;
  return (
    <section aria-labelledby={heading} className="pb-2">
      <h2
        id={heading}
        className="flex h-7 items-center px-2 font-medium text-sidebar-muted-foreground text-xs"
      >
        Recent
      </h2>
      <ul className="flex flex-col gap-px">
        {rows.map(({ key, app, thread }) => {
          const shared = { active: key === current, jumpLabel: jumpLabels?.get(key) };
          if (app) {
            return <AppLine key={key} row={app} {...shared} onOpen={() => onOpenApp(app.path)} />;
          }
          const place = `${thread.environmentId}:${thread.projectId}`;
          const project = projects.get(place);
          const id = thread.runtime?.providerInstanceId ?? thread.modelSelection.instanceId;
          const agent = agents.get(thread.environmentId)?.get(id);
          const ref = scopeThreadRef(thread.environmentId, thread.id);
          return (
            <Line
              key={key}
              title={thread.title}
              icon={
                agent ? (
                  <ProviderInstanceIcon
                    driverKind={agent.driverKind}
                    displayName={agent.displayName}
                    accentColor={agent.accentColor}
                    acpRegistryAgentId={agent.acpRegistryAgentId}
                    acpRegistryIconUrl={agent.acpRegistryIconUrl}
                    iconClassName="size-4 shrink-0"
                  />
                ) : null
              }
              app={agent?.displayName ?? "Hyperlattice"}
              place={
                project && !project.isScratch ? (projectNames.get(place) ?? project.title) : ""
              }
              at={resolveThreadActivityTimestamp(thread) ?? ""}
              busy={isThreadWorking(thread)}
              needs={resolveThreadRequest(thread) === null ? null : "you"}
              {...shared}
              onOpen={() => onOpen(ref)}
              onMenu={(event) => {
                event.preventDefault();
                onMenu(ref, { x: event.clientX, y: event.clientY }, contextMenuSourceOf(event));
              }}
              editor={
                rename?.key === key ? (
                  <TitleInput
                    title={rename.title}
                    onChange={rename.onChange}
                    onCommit={() => rename.onCommit(ref, rename.title)}
                    onCancel={rename.onCancel}
                  />
                ) : null
              }
            />
          );
        })}
      </ul>
      {rows.length === 0 && known ? (
        <p className="px-2 py-1 text-sidebar-muted-foreground text-xs">
          What you work on in your apps shows up here for {DAYS} days.
        </p>
      ) : null}
      {error ? (
        <p role="alert" className="px-2 py-1 text-destructive-foreground text-xs">
          {error}
        </p>
      ) : null}
      {count > SHOWN ? (
        <Small onClick={() => setAll(!all)}>{all ? "Show less" : `Show all ${count}`}</Small>
      ) : null}
      <Small expanded={every} onClick={() => useEvery.setState({ open: !every })}>
        <ChevronRightIcon
          aria-hidden
          className={cn("size-3 transition-transform", every && "rotate-90")}
        />
        All Hyperlattice threads
      </Small>
    </section>
  );
}

/**
 * The place of Recent in the sidebar's list, right below the pinned threads. It is also the
 * boundary that a dragged thread crosses there, as `SidebarDragBoundary` is, so that Recent moves
 * along with the rows around it.
 */
export function RecentSlot({
  label,
  visible,
  isDropTarget,
  children,
}: {
  label: string;
  visible: boolean;
  isDropTarget: boolean;
  children: ReactNode;
}) {
  const { setNodeRef, transform, transition } = useSortable({
    id: sidebarMarkerId("pinned-divider"),
    disabled: SIDEBAR_SORTABLE_DRAG_DISABLED,
    animateLayoutChanges: animateSidebarLayoutChanges,
  });
  return (
    <li
      ref={setNodeRef}
      data-thread-selection-safe
      data-testid="sidebar-pinned-divider"
      className={cn("relative -mb-px list-none", visible && "pt-6")}
      style={{ transform: CSS.Translate.toString(transform), transition }}
    >
      {visible ? (
        <div className="sidebar-drag-boundary-label pointer-events-none absolute inset-x-2 top-1 flex h-4 items-center gap-2">
          <span
            className={cn(
              "shrink-0 font-medium text-xs",
              isDropTarget ? "text-primary" : "text-sidebar-foreground/80",
            )}
          >
            {label}
          </span>
          <span
            aria-hidden
            className={cn(
              "h-px flex-1",
              isDropTarget ? "bg-primary/50" : "bg-sidebar-foreground/25",
            )}
          />
        </div>
      ) : null}
      {children}
    </li>
  );
}

/** What a search found in other apps, as options after the sidebar's own results. */
export function AppResults({
  rows,
  active,
  scrolls,
  current,
  idOf,
  onHighlight,
  onOpen,
}: {
  rows: readonly Row[];
  /** The index of the highlighted one. */
  active: number;
  scrolls: boolean;
  current: string | null;
  idOf: (index: number) => string;
  onHighlight: (index: number) => void;
  onOpen: (path: string) => void;
}) {
  if (rows.length === 0) return null;
  return (
    <>
      <li
        role="presentation"
        className="flex h-7 items-center px-2 font-medium text-sidebar-muted-foreground text-xs"
      >
        In your apps
      </li>
      {rows.map(({ key, app }, index) =>
        app ? (
          <AppLine
            key={key}
            row={app}
            active={key === current}
            onOpen={() => onOpen(app.path)}
            option={{
              id: idOf(index),
              selected: index === active,
              scrolls,
              onHighlight: () => index !== active && onHighlight(index),
            }}
          />
        ) : null,
      )}
    </>
  );
}

/** Works as `ThreadRenameInput` does in the sidebar's own rows. */
function TitleInput({
  title,
  onChange,
  onCommit,
  onCancel,
}: {
  title: string;
  onChange: (title: string) => void;
  onCommit: () => void;
  onCancel: () => void;
}) {
  // Enter and Escape take the field away, and that blur must not save again.
  const done = useRef(false);
  return (
    <input
      autoFocus
      value={title}
      dir="auto"
      aria-label="Thread title"
      onChange={(event) => onChange(event.target.value)}
      onFocus={(event) => event.currentTarget.select()}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.nativeEvent.isComposing || (event.key !== "Enter" && event.key !== "Escape")) {
          return;
        }
        event.preventDefault();
        done.current = true;
        if (event.key === "Enter") onCommit();
        else onCancel();
      }}
      onBlur={() => done.current || onCommit()}
      className="w-full rounded-sm bg-card px-1 text-card-foreground text-sm outline-none ring-1 ring-input ring-inset focus:ring-foreground"
    />
  );
}

const Small = ({
  expanded,
  onClick,
  children,
}: {
  expanded?: boolean;
  onClick: () => void;
  children: ReactNode;
}) => (
  <button
    type="button"
    aria-expanded={expanded}
    onClick={onClick}
    className="flex cursor-pointer items-center gap-1 rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
  >
    {children}
  </button>
);

type LineProps = {
  title: string;
  icon: ReactNode;
  app: string;
  place: string;
  at: string;
  busy: boolean;
  /** Whose answer it waits for. */
  needs: string | null;
  active: boolean;
  jumpLabel?: string | undefined;
  onOpen: () => void;
  onMenu?: (event: MouseEvent) => void;
  /** Takes the place of the title. */
  editor?: ReactNode;
  /** It is a result of the search, whose field keeps the focus. */
  option?: { id: string; selected: boolean; scrolls: boolean; onHighlight: () => void };
};

const AppLine = ({
  row,
  ...rest
}: { row: AppRow } & Pick<LineProps, "active" | "jumpLabel" | "onOpen" | "option">) => (
  <Line
    title={row.title}
    icon={
      <AppIcon
        app={{ name: row.app, site: null, ...(row.appId ? { id: row.appId } : {}) }}
        className="size-4 shrink-0 rounded-[28%]"
      />
    }
    app={row.app}
    place={row.place}
    at={row.at}
    busy={row.busy}
    needs={row.needs}
    {...rest}
  />
);

const intoView = (element: HTMLElement | null) => element?.scrollIntoView({ block: "nearest" });

/** Looks like one of the sidebar's own cards, with the app where those have the project. */
function Line({
  title,
  icon,
  app,
  place,
  at,
  busy,
  needs,
  active,
  jumpLabel,
  onOpen,
  onMenu,
  editor,
  option,
}: LineProps) {
  const look = cn(
    "block w-full rounded-md px-2.5 py-1.5 text-left text-sidebar-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
    active ? "bg-sidebar-row-active" : option?.selected ? "bg-sidebar-row-hover" : "",
  );
  const about = (
    <span className="flex h-5 min-w-0 items-center gap-1.5 text-secondary-label text-xs">
      {icon}
      <span className="min-w-0 flex-1 truncate">
        {app}
        {place ? <span className="opacity-75"> · {place}</span> : null}
      </span>
      <span className={cn("shrink-0", jumpLabel && JUMP_HINT_SLOT_CLASS_NAME)}>
        {needs !== null ? (
          <span className="text-warning-foreground">Needs {needs}</span>
        ) : busy ? (
          <span className="text-info-foreground">Working</span>
        ) : (
          <span className="tabular-nums">
            <RelativeTimeLabel timestamp={at} />
          </span>
        )}
        {jumpLabel ? <JumpHintBadge label={jumpLabel} /> : null}
      </span>
    </span>
  );
  if (editor) {
    return (
      <li className="list-none">
        <div className={look}>
          {about}
          {editor}
        </div>
      </li>
    );
  }
  return (
    <li className="list-none" role={option ? "presentation" : undefined}>
      <button
        type="button"
        aria-current={active ? "page" : undefined}
        title={title}
        onClick={onOpen}
        onContextMenu={onMenu}
        {...(option
          ? {
              ref: option.selected && option.scrolls ? intoView : undefined,
              id: option.id,
              role: "option",
              tabIndex: -1,
              "aria-selected": option.selected,
              onMouseMove: option.onHighlight,
              onPointerDown: (event) => event.preventDefault(),
            }
          : {})}
        className={cn(look, "cursor-pointer", !active && "hover:bg-sidebar-row-hover")}
      >
        {about}
        <span className="block truncate text-sm">{title}</span>
      </button>
    </li>
  );
}
