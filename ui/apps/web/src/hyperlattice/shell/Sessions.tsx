import { invoke, isTauri } from "@tauri-apps/api/core";
import { useRouter, useLocation } from "@tanstack/react-router";
import { useEffect, useState, useRef } from "react";
import { useQuietThreadShells } from "../../state/entities";
import { useSidebarMobile, SidebarInset } from "../../components/ui/sidebar";
import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { ownsTitleBar } from "../../env";
import { useApps } from "../apps/apps";
import { describe } from "../links";
import { whileShown } from "../whileShown";

type Session = {
  id: string;
  machine: string;
  native_id: string;
  title: string;
  tool: string;
  state: string;
  is_subagent?: boolean;
  agent?: string;
};
type Machine = { id: string; name: string; owner: string | null; online: boolean };
type Transcript = {
  version: string;
  items: { kind: string; text?: string; name?: string; seq: number }[] | null;
  earlier: boolean;
};
const ask = <T,>(method: string, params?: object) =>
  invoke<T>("links", { call: { method, params } });
const tools: Record<string, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
  cursor: "Cursor",
  devin: "Devin",
  pi: "Pi",
};

/** `read` gets what it gave before. If that is still true, giving it back saves a render. */
function usePoll<T>(read: (before: T | undefined) => Promise<T>, delay: number) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState("");
  const latest = useRef(read);
  useEffect(() => {
    latest.current = read;
  });
  useEffect(() => {
    if (!isTauri()) return;
    let done = false;
    let before: T | undefined;
    const stop = whileShown(async () => {
      try {
        before = await latest.current(before);
        if (done) return;
        setData(before);
        setError("");
      } catch (e) {
        before = undefined;
        if (done) return;
        setError(describe(e));
        setData(undefined);
      }
    }, delay);
    return () => {
      done = true;
      stop();
    };
  }, [delay]);
  return { data, error };
}

/** What the list shows of the daemon's threads, which can be thousands. */
function activeIn(threads: readonly Session[], machines: readonly Machine[]) {
  const online = new Map(machines.filter((m) => m.online).map((m) => [m.id, m]));
  const seen = new Set<string>();
  return threads.flatMap((thread) => {
    const { id, native_id, title, tool, agent, state } = thread;
    const machine = online.get(thread.machine);
    if (
      !machine ||
      (state !== "working" && state !== "blocked") ||
      thread.is_subagent ||
      native_id.startsWith("thread:subagent:")
    )
      return [];
    // Peers withhold provider IDs. Their daemon session ID is still stable.
    const key = JSON.stringify([machine.id, agent ?? tool, native_id || id]);
    if (seen.has(key)) return [];
    seen.add(key);
    const { name, owner } = machine;
    return [{ id, native_id, title, tool, agent, machine: { id: machine.id, name, owner } }];
  });
}

export function Sessions({ query }: { query: string }) {
  const { history } = useRouter();
  const current = useLocation({ select: (l) => l.href });
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const { apps } = useApps();
  const native = useQuietThreadShells();
  const [all, expand] = useState(false);
  const { data, error } = usePoll<ReturnType<typeof activeIn>>(async (before) => {
    const [threads, machines] = await Promise.all([
      ask<Session[]>("threads"),
      ask<Machine[]>("machines"),
    ]);
    const active = activeIn(threads, machines);
    return before && JSON.stringify(before) === JSON.stringify(active) ? before : active;
  }, 5000);
  const ids = new Set<string>(native.map((t) => t.id));
  const rows = [];
  for (const t of data ?? []) {
    if (ids.has(t.native_id)) continue;
    const { machine } = t;
    const host = apps?.mine.find((app) => app.id === t.tool.replaceAll("_", ""))?.name;
    rows.push({
      path: `/apps?session=${t.id}&machine=${machine.id}`,
      title: t.title || "Untitled session",
      detail: [host ?? tools[t.tool] ?? tools[t.agent ?? ""] ?? "ADE", machine.owner, machine.name]
        .filter(Boolean)
        .join(" · "),
    });
  }
  const match = rows.filter((row) =>
    (row.title + " " + row.detail).toLowerCase().includes(query.trim().toLowerCase()),
  );
  if (!match.length && !error) return null;
  return (
    <section aria-label="Active threads" className="mb-2 border-b border-sidebar-border pb-2">
      <div className="px-2 py-1 text-xs text-sidebar-muted-foreground">Active threads</div>
      {error && <p className="px-2 text-xs text-muted-foreground">{error}</p>}
      {(all ? match : match.slice(0, 4)).map((row) => (
        <button
          key={row.path}
          type="button"
          title={row.title + " · " + row.detail}
          aria-current={current === row.path ? "page" : undefined}
          className="block w-full cursor-pointer rounded-lg px-2 py-1.5 text-left hover:bg-sidebar-row-hover aria-[current=page]:bg-sidebar-row-active"
          onClick={() => {
            history.push(row.path);
            if (isMobile) setOpenMobile(false);
          }}
        >
          <span className="block truncate text-sm font-medium">{row.title}</span>
          <span className="block truncate text-xs text-sidebar-muted-foreground">{row.detail}</span>
        </button>
      ))}
      {match.length > 4 && (
        <button
          className="cursor-pointer px-2 text-xs text-sidebar-muted-foreground"
          onClick={() => expand(!all)}
        >
          {all ? "Show less" : `Show all ${match.length}`}
        </button>
      )}
    </section>
  );
}

export function SessionView({ session, machine }: { session: string; machine: string }) {
  const [limit, setLimit] = useState(100);
  // A version also says for how many messages it is.
  const { data, error } = usePoll<Transcript | undefined>(async (before) => {
    const chat = await ask<Transcript>("chat", {
      machine,
      thread: session,
      limit,
      known: before?.version,
    });
    return chat.items ? chat : before;
  }, 2500);
  const bottom = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  useEffect(() => {
    if (follow.current) bottom.current?.scrollIntoView();
  }, [data]);
  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden">
      <WorkspacePageHeader electron={ownsTitleBar}>Live transcript · Read only</WorkspacePageHeader>
      <div
        className="min-h-0 flex-1 overflow-auto"
        onScroll={(e) => {
          const el = e.currentTarget;
          follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
        }}
      >
        <div className="mx-auto max-w-3xl space-y-5 px-5 py-8">
          {error || (!data ? "Loading…" : null)}
          {data?.earlier && limit < 2000 && (
            <button
              className="cursor-pointer text-sm text-muted-foreground"
              onClick={() => {
                follow.current = false;
                setLimit(Math.min(limit * 2, 2000));
              }}
            >
              Load earlier messages
            </button>
          )}
          {data?.items?.length === 0 && "No messages yet"}
          {data?.items?.map(({ kind, seq, name, text }) =>
            kind === "thought" ? null : (
              // Not the index: it shifts as older messages drop out, and would draw all of them anew.
              <Item key={kind + seq} kind={kind} name={name} text={text} />
            ),
          )}
          <div ref={bottom} />
        </div>
      </div>
    </SidebarInset>
  );
}

/** Its props are plain values, so only new messages render when the transcript grows. */
function Item({
  kind,
  name,
  text,
}: {
  kind: string;
  name: string | undefined;
  text: string | undefined;
}) {
  return (
    <div className={kind === "user" ? "ml-auto max-w-[85%] rounded-2xl bg-muted px-4 py-3" : ""}>
      <div className="mb-1 text-xs text-muted-foreground">
        {kind === "user" ? "User" : (name ?? "Agent")}
      </div>
      <p className="whitespace-pre-wrap text-sm wrap-anywhere">{text}</p>
    </div>
  );
}
