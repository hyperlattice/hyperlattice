import { invoke } from "@tauri-apps/api/core";
import { useRouter } from "@tanstack/react-router";
import { ExternalLinkIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { Button } from "../../components/ui/button";
import { SidebarInset } from "../../components/ui/sidebar";
import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { ownsTitleBar } from "../../env";
import { type App, appPath, theApp, useApps } from "../apps/apps";
import { useAction } from "../links";
import { appOf, type Machine, type Session } from "./recentThreads";
import { usePoll } from "./usePoll";

type Transcript = {
  version: string;
  items: { kind: string; text?: string; name?: string; seq: number }[] | null;
  earlier: boolean;
};
const ask = <T,>(method: string, params?: object) =>
  invoke<T>("links", { call: { method, params } });

/** Goes on in the app that the thread is in, at the thread itself if the app has links to them. */
function Continue({ session, machine }: { session: string; machine: string }) {
  const { apps } = useApps();
  const { history } = useRouter();
  const { busy, problem, run } = useAction();
  const [thread, setThread] = useState<Session>();
  useEffect(() => {
    let current = true;
    Promise.all([ask<Session[]>("threads"), ask<Machine[]>("machines")])
      .then(([threads, machines]) => {
        // Its app is on that computer.
        const here = machines[0];
        if (current && here?.id === machine && here.owner === null && here.online) {
          setThread(threads.find((row) => row.id === session && row.machine === machine));
        }
      })
      // The transcript says what is wrong.
      .catch(() => undefined);
    return () => {
      current = false;
    };
  }, [session, machine]);
  const id = thread && appOf(thread).app;
  const app = [...(apps?.mine ?? []), ...(apps?.more ?? [])].find(
    (entry: App) => entry.id === id && entry.installed,
  );
  if (!thread || !app) return null;
  return (
    <>
      {problem ? (
        <span role="alert" className="truncate text-destructive-foreground text-xs">
          {problem}
        </span>
      ) : null}
      <Button
        size="sm"
        variant="outline"
        disabled={busy}
        onClick={() =>
          void run(async () => {
            const kept = await theApp.keep(app);
            history.push(appPath(kept, app.threads ? { thread: thread.native_id } : {}));
          })
        }
      >
        <ExternalLinkIcon />
        Open in {app.name}
      </Button>
    </>
  );
}

export function SessionView({ session, machine }: { session: string; machine: string }) {
  const [limit, setLimit] = useState(100);
  // A version also says for how many messages it is.
  const { data, error } = usePoll<Transcript | undefined>(
    async (before) => {
      const chat = await ask<Transcript>("chat", {
        machine,
        thread: session,
        limit,
        known: before?.version,
      });
      return chat.items ? chat : before;
    },
    2500,
    limit,
  );
  const bottom = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  useEffect(() => {
    if (follow.current) bottom.current?.scrollIntoView();
  }, [data]);
  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden">
      <WorkspacePageHeader electron={ownsTitleBar}>
        <span className="min-w-0 flex-1 truncate">Live transcript · Read only</span>
        <Continue session={session} machine={machine} />
      </WorkspacePageHeader>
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
