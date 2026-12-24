import { invoke, isTauri } from "@tauri-apps/api/core";
import { useRouter, useLocation } from "@tanstack/react-router";
import { useEffect, useState, useRef } from "react";
import { useQuietThreadShells } from "../../state/entities";
import { useSidebarMobile, SidebarInset } from "../../components/ui/sidebar";
import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { ownsTitleBar } from "../../env";
import { appPath, useApps } from "../apps/apps";
import { describe } from "../links";

type Session = {
  id: string;
  machine: string;
  native_id: string;
  title: string;
  tool: string;
  state: string;
  updated_at: string;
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

function usePoll<T>(read: () => Promise<T>, delay: number) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState("");
  const latest = useRef(read);
  useEffect(() => {
    latest.current = read;
  });
  useEffect(() => {
    if (!isTauri()) return;
    let done = false,
      timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const result = await latest.current();
        if (!done) {
          setData(result);
          setError("");
        }
      } catch (e) {
        if (!done) {
          setError(describe(e));
          setData(undefined);
        }
      }
      if (!done) timer = setTimeout(() => void poll(), delay);
    }
    void poll();
    return () => {
      done = true;
      clearTimeout(timer);
    };
  }, [delay]);
  return { data, error };
}

export function Sessions({ query }: { query: string }) {
  const { history } = useRouter();
  const current = useLocation({ select: (l) => l.href });
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const { apps, pages } = useApps();
  const native = useQuietThreadShells();
  const [all, expand] = useState(false);
  const { data, error } = usePoll(
    async () => Promise.all([ask<Session[]>("threads"), ask<Machine[]>("machines")]),
    5000,
  );
  const [threads, machines] = data ?? [[], []];
  const ids = new Set<string>(native.map((t) => t.id));
  const rows = pages.flatMap((page) => {
    const app = apps?.mine.find((a) => a.id === page.id);
    return app && page.title && page.title !== app.name
      ? [{ path: appPath(app.id), title: page.title, detail: app.name + " · Open" }]
      : [];
  });
  const rank = (thread: Session) => Number(thread.state === "idle");
  for (const t of threads.toSorted((a, b) => rank(a) - rank(b))) {
    if (ids.has(t.native_id)) continue;
    const machine = machines.find((m) => m.id === t.machine);
    const owner = [machine?.owner, machine?.name].filter(Boolean).join(" · ");
    rows.push({
      path: `/apps?session=${t.id}&machine=${t.machine}`,
      title: t.title || "Untitled session",
      detail: [
        tools[t.tool] ?? "ADE",
        owner,
        machine?.online === false
          ? "Offline"
          : t.state === "idle"
            ? new Date(t.updated_at).toLocaleDateString()
            : t.state,
      ]
        .filter(Boolean)
        .join(" · "),
    });
  }
  const match = rows.filter((row) =>
    (row.title + " " + row.detail).toLowerCase().includes(query.trim().toLowerCase()),
  );
  if (!match.length && !error) return null;
  return (
    <section aria-label="App threads" className="mb-2 border-b border-sidebar-border pb-2">
      <div className="px-2 py-1 text-xs text-sidebar-muted-foreground">App threads</div>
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
  const last = useRef<Transcript | null>(null);
  const [limit, setLimit] = useState(100);
  const { data, error } = usePoll(async () => {
    try {
      const chat = await ask<Transcript>("chat", {
        machine,
        thread: session,
        limit,
        known: last.current?.version,
      });
      if (chat.items) last.current = chat;
      return last.current;
    } catch (e) {
      last.current = null;
      throw e;
    }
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
                last.current = null;
                follow.current = false;
                setLimit(Math.min(limit * 2, 2000));
              }}
            >
              Load earlier messages
            </button>
          )}
          {data?.items?.length === 0 && "No messages yet"}
          {data?.items?.map((item, i) =>
            item.kind === "thought" ? null : (
              <div
                key={item.seq + "-" + i}
                className={
                  item.kind === "user" ? "ml-auto max-w-[85%] rounded-2xl bg-muted px-4 py-3" : ""
                }
              >
                <div className="mb-1 text-xs text-muted-foreground">
                  {item.kind === "user" ? "User" : (item.name ?? "Agent")}
                </div>
                <p className="whitespace-pre-wrap text-sm wrap-anywhere">{item.text}</p>
              </div>
            ),
          )}
          <div ref={bottom} />
        </div>
      </div>
    </SidebarInset>
  );
}
