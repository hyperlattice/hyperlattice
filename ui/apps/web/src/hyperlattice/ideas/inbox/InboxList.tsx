import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import { formatCompactRelativeTime } from "@t3tools/client-runtime/relative-time";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { useMessages } from "gt-react";
import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";

import { SharedTooltipTrigger } from "../../../components/ui/shared-tooltip";
import { useNowMinute } from "../../../hooks/useNowMinute";
import { useClientSettings } from "../../../hooks/useSettings";
import { formatChatTimestampTooltip } from "../../../timestampFormat";
import { projectKey } from "../persist";
import { setLater } from "./later";
import {
  entryKey,
  entryVersion,
  INBOX_SECTION_LABEL,
  INBOX_SECTIONS,
  type InboxGroups,
  type InboxSection as Section,
  type InboxSort,
  sortedInboxEntries,
  type InboxAttention,
} from "./inbox";

type InboxRow = {
  attention: InboxAttention;
  thread: EnvironmentThreadShell;
  title: string;
  project: string | undefined;
  searchTitle: string;
  searchProject: string | undefined;
};
const PAGE_SIZE = 25;

export function InboxList({
  groups,
  projectNames,
  onOpenThread,
  onClose,
}: {
  groups: InboxGroups<EnvironmentThreadShell>;
  projectNames: ReadonlyMap<string, string>;
  onOpenThread: (thread: ScopedThreadRef) => void;
  onClose: () => void;
}) {
  const [filter, setFilter] = useState<"waiting" | Section>("waiting");
  const [order, setOrder] = useState<InboxSort>("newest");
  const [query, setQuery] = useState("");
  const [undo, setUndo] = useState<{ id: string; version: string } | null>(null);
  const inbox = useRef<HTMLDivElement>(null);
  const undoButton = useRef<HTMLButtonElement>(null);
  const pendingFocus = useRef<{ id: string } | { index: number } | null>(null);

  // A move removes the focused button. Keep its position, or follow the thread on undo.
  useLayoutEffect(() => {
    const target = pendingFocus.current;
    if (!target || !inbox.current) return;
    pendingFocus.current = null;
    const rows = inbox.current.querySelectorAll<HTMLButtonElement>("[data-inbox-thread]");
    const next =
      "id" in target
        ? Array.from(rows).find((row) => row.dataset.inboxThread === target.id)
        : rows[Math.min(target.index, rows.length - 1)];
    (next ?? undoButton.current ?? inbox.current.querySelector("input"))?.focus();
  }, [groups, undo]);

  function moveThread(id: string, version: string, defer: boolean) {
    const buttons = inbox.current?.querySelectorAll<HTMLButtonElement>("[data-inbox-thread]");
    if (buttons) {
      const index = Array.from(buttons).findIndex((button) => button.dataset.inboxThread === id);
      pendingFocus.current = { index };
    }
    setLater(id, version, defer);
    if (defer) setUndo({ id, version });
  }

  const waiting = groups["needs-input"].length + groups["to-review"].length;
  const sections = useMemo(
    () =>
      INBOX_SECTIONS.filter((section) =>
        filter === "waiting"
          ? section === "needs-input" || section === "to-review"
          : section === filter,
      ).map((section) => ({
        section,
        rows: sortedInboxEntries(groups[section], order).map(({ thread, attention }): InboxRow => {
          const title = thread.title?.trim() || "Untitled thread";
          const project = projectNames.get(projectKey(thread.environmentId, thread.projectId));
          return {
            thread,
            attention,
            title,
            project,
            searchTitle: title.toLowerCase(),
            searchProject: project?.toLowerCase(),
          };
        }),
      })),
    [filter, groups, order, projectNames],
  );
  const needle = query.trim().toLowerCase();
  const results = sections.map(({ section, rows }) => ({
    section,
    rows: needle
      ? rows.filter(
          (row) => row.searchTitle.includes(needle) || row.searchProject?.includes(needle),
        )
      : rows,
  }));
  const count = results.reduce((sum, group) => sum + group.rows.length, 0);

  return (
    <div
      ref={inbox}
      role="region"
      aria-label="Inbox"
      className="flex flex-col gap-1"
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing || event.defaultPrevented) return;
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          if (query) {
            event.currentTarget.querySelector("input")?.focus();
            setQuery("");
          } else onClose();
          return;
        }
        if (event.target instanceof HTMLSelectElement) return;
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
        const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>("input, button"));
        const index = items.indexOf(event.target as HTMLElement);
        const next = items[index + (event.key === "ArrowDown" ? 1 : -1)];
        if (next) {
          event.preventDefault();
          event.stopPropagation();
          next.focus();
        }
      }}
    >
      <div className="flex flex-wrap items-center gap-1 px-1">
        <select
          aria-label="Inbox status"
          className="h-7 max-w-full rounded-md border border-sidebar-border bg-sidebar text-xs"
          value={filter}
          onChange={(event) => setFilter(event.target.value as typeof filter)}
        >
          <option value="waiting">Waiting ({waiting})</option>
          {INBOX_SECTIONS.map((section) => (
            <option key={section} value={section}>
              {INBOX_SECTION_LABEL[section]} ({groups[section].length})
            </option>
          ))}
        </select>
        <select
          aria-label="Inbox sort order"
          className="h-7 max-w-full rounded-md border border-sidebar-border bg-sidebar text-xs"
          value={order}
          onChange={(event) => setOrder(event.target.value as InboxSort)}
        >
          <option value="newest">Newest</option>
          <option value="oldest">Oldest</option>
        </select>
        <input
          type="search"
          aria-label="Search inbox by thread or project"
          placeholder="Search"
          className="h-7 min-w-20 flex-1 rounded-md border border-sidebar-border px-2 text-xs"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      </div>
      {undo &&
      filter !== "later" &&
      groups.later.some((row) => entryKey(row) === undo.id && entryVersion(row) === undo.version) ? (
        <div role="status" className="flex items-center justify-between px-2 text-xs">
          Moved to Later
          <button
            ref={undoButton}
            type="button"
            className="h-7 cursor-pointer underline"
            onClick={() => {
              pendingFocus.current = { id: undo.id };
              setLater(undo.id, undo.version, false);
              setUndo(null);
            }}
          >
            Undo
          </button>
        </div>
      ) : null}
      <p role="status" className={count ? "sr-only" : "px-2 py-1 text-muted-foreground text-xs"}>
        {count
          ? `${count} ${count === 1 ? "thread" : "threads"}`
          : needle
            ? "No matching threads."
            : filter === "waiting"
              ? "Nothing waits for you."
              : "No threads in this section."}
      </p>
      {results.map(({ section, rows }) => (
        <InboxSection
          key={`${section}:${filter}:${order}:${needle}`}
          section={section}
          onMove={moveThread}
          rows={rows}
          onOpenThread={onOpenThread}
        />
      ))}
    </div>
  );
}

function InboxSection({
  section,
  onMove,
  rows,
  onOpenThread,
}: {
  section: Section;
  onMove: (id: string, version: string, defer: boolean) => void;
  rows: readonly InboxRow[];
  onOpenThread: (thread: ScopedThreadRef) => void;
}) {
  const id = useId();
  const m = useMessages();
  const now = Date.parse(`${useNowMinute()}:00.000Z`);
  const timestampFormat = useClientSettings((settings) => settings.timestampFormat);
  const [limit, setLimit] = useState(PAGE_SIZE);
  const list = useRef<HTMLUListElement>(null);
  const firstAdded = useRef<number | null>(null);
  useLayoutEffect(() => {
    if (firstAdded.current === null) return;
    list.current?.children[firstAdded.current]?.querySelector("button")?.focus();
    firstAdded.current = null;
  }, [limit]);
  if (rows.length === 0) return null;
  return (
    <section aria-labelledby={id}>
      <h2 id={id} className="px-2 pb-0.5 font-medium text-sidebar-muted-foreground text-xs">
        {INBOX_SECTION_LABEL[section]}
        <span className="ps-1.5 font-normal tabular-nums">{rows.length}</span>
      </h2>
      <ul ref={list}>
        {rows.slice(0, limit).map(({ thread, title, project, attention }) => {
          const key = entryKey(thread);
          const version = section === "done" ? null : entryVersion(thread);
          const defer = section !== "later";
          const { reason, timestamp, updated } = attention;
          const age = timestamp && formatCompactRelativeTime(timestamp, m, now);
          const exact = timestamp && formatChatTimestampTooltip(timestamp, timestampFormat, m);
          const tooltip = [title, project, reason, exact && (updated ? `Updated ${exact}` : exact)]
            .filter(Boolean)
            .join(" · ");
          return (
            <li key={key} className="flex items-center">
              <SharedTooltipTrigger
                label={tooltip}
                side="right"
                render={
                  <button
                    data-inbox-thread={key}
                    type="button"
                    onClick={() => onOpenThread(scopeThreadRef(thread.environmentId, thread.id))}
                    className="min-w-0 flex-1 cursor-pointer rounded-md px-2 py-1 text-left outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
                  />
                }
              >
                <span className="block truncate text-sidebar-foreground text-sm">{title}</span>
                <span className="flex items-center gap-1.5 overflow-hidden text-muted-foreground text-xs">
                  <span className="shrink-0">{reason}</span>
                  {age ? (
                    <span className="shrink-0 tabular-nums">
                      {updated ? `Updated ${age}` : age}
                    </span>
                  ) : null}
                  {project ? <span className="ms-auto truncate">{project}</span> : null}
                </span>
              </SharedTooltipTrigger>
              {version ? (
                <button
                  type="button"
                  aria-label={defer ? `Move ${title} to Later` : `Restore ${title} to Waiting`}
                  className="h-7 cursor-pointer rounded-md px-1 text-muted-foreground text-xs hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring"
                  onClick={() => onMove(key, version, defer)}
                >
                  {defer ? "Later" : "Restore"}
                </button>
              ) : null}
            </li>
          );
        })}
      </ul>
      {limit < rows.length ? (
        <button
          type="button"
          className="h-7 cursor-pointer rounded-md px-2 text-muted-foreground text-xs hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring"
          onClick={() => {
            firstAdded.current = limit;
            setLimit(limit + PAGE_SIZE);
          }}
        >
          Show {Math.min(PAGE_SIZE, rows.length - limit)} more
          <span className="sr-only"> in {INBOX_SECTION_LABEL[section]}</span>
          {` (${limit} of ${rows.length} shown)`}
        </button>
      ) : null}
    </section>
  );
}
