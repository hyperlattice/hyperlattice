import { useLocation, useRouter } from "@tanstack/react-router";
import { PlusIcon } from "lucide-react";
import { useId, useState } from "react";

import { SidebarHeaderIconButton } from "../../components/sidebar/SidebarThreadHeader";
import { useSidebarMobile } from "../../components/ui/sidebar";
import { cn } from "../../lib/utils";
import { readLocalApi } from "../../localApi";
import { AppIcon } from "./AppIcon";
import { useAction } from "../links";
import { menuHandlers, type ShowMenu } from "../people/Tile";
import { type App, type AppId, type Ask, appPath, theApp, useApps } from "./apps";
import { RemoveApp } from "./RemoveApp";

const SHOWN = 5;

/** The apps that you keep here. A dot says that one is open, here or in its own window. */
export function AppList() {
  const { apps, pages } = useApps();
  const { history } = useRouter();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const current = useLocation({
    select: ({ pathname, search }) =>
      pathname === "/apps" ? ((search as { app?: string }).app ?? "") : null,
  });
  const [all, setAll] = useState(false);
  const [removed, setRemoved] = useState<App | null>(null);
  const { problem, run } = useAction();
  const heading = useId();
  if (!apps) return null;
  const { mine } = apps;
  const go = (id?: AppId, ask?: Ask) => {
    if (isMobile) setOpenMobile(false);
    history.push(appPath(id, ask));
  };
  const leave = (id: AppId) => {
    if (current === id) history.push("/apps");
  };
  const menu =
    (app: App, open: boolean): ShowMenu =>
    (at, source) =>
      void readLocalApi()
        ?.contextMenu.show(
          [
            { id: "open", label: open ? "Show" : "Open" },
            ...(app.starts ? [{ id: "new", label: "New thread" } as const] : []),
            ...(app.terminal ? [] : app.window
              ? [{ id: "outside", label: "Move out", disabled: !open } as const]
              : [
                  { id: "reload", label: "Reload", disabled: !open } as const,
                  {
                    id: "quit",
                    label: app.serves ? "Quit" : "Close",
                    ...(app.serves && open ? { detail: "Stops its agents" } : {}),
                    disabled: !open,
                  } as const,
                ]),
            { id: "remove", label: "Remove…", destructive: true, separatorBefore: true },
          ],
          at,
          source,
          { minWidth: 160 },
        )
        .then((choice) => {
          if (choice === "open") go(app.id);
          if (choice === "new") go(app.id, { start: "" });
          if (choice === "reload") void run(() => theApp.act(app.id, "reload"));
          if (choice === "outside") {
            leave(app.id);
            void run(() => theApp.act(app.id, "outside"));
          }
          if (choice === "quit") {
            // First, or the page on screen would open it again.
            leave(app.id);
            void run(() => theApp.quit(app.id));
          }
          if (choice === "remove") setRemoved(app);
        });
  // The one on screen stays in view.
  const shown = all ? mine : mine.filter(({ id }, index) => index < SHOWN || id === current);
  return (
    <section aria-labelledby={heading} className="px-(--sidebar-content-inset) pb-1">
      <div className="flex h-7 items-center ps-2">
        <h2
          id={heading}
          className="flex-1 select-none font-medium text-sidebar-muted-foreground text-xs"
        >
          <button
            type="button"
            onClick={() => history.push("/")}
            className="cursor-pointer hover:text-sidebar-foreground"
          >
            Apps
          </button>
        </h2>
        <SidebarHeaderIconButton label="Add an app" onClick={() => go()}>
          <PlusIcon />
        </SidebarHeaderIconButton>
      </div>
      <ul className={cn("flex flex-col gap-px", all && "max-h-[35vh] overflow-y-auto")}>
        {shown.map((app) => {
          const page = pages.find(({ id }) => id === app.id);
          return (
            <li key={app.id}>
              <button
                type="button"
                aria-current={current === app.id ? "page" : undefined}
                title={app.site ?? undefined}
                onClick={() => go(app.id)}
                {...menuHandlers(menu(app, page !== undefined))}
                className={cn(
                  "flex h-8 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
                  current === app.id && "bg-sidebar-row-active",
                )}
              >
                <AppIcon app={app} className="size-5 shrink-0 rounded-[28%]" />
                <span
                  className={cn(
                    "min-w-0 flex-1 truncate",
                    page ? "text-sidebar-foreground" : "text-sidebar-muted-foreground",
                  )}
                >
                  {app.name}
                </span>
                {page || app.running ? (
                  <span className="size-1.5 shrink-0 rounded-full bg-success">
                    <span className="sr-only">Open</span>
                  </span>
                ) : app.installed ? null : (
                  <span className="shrink-0 text-sidebar-muted-foreground text-xs">
                    Not installed
                  </span>
                )}
              </button>
            </li>
          );
        })}
      </ul>
      {mine.length === 0 ? (
        <button
          type="button"
          onClick={() => go()}
          className="w-full cursor-pointer rounded-lg px-2 py-1 text-left text-sidebar-muted-foreground text-xs outline-none hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          Use Claude, Cursor and your other apps here
        </button>
      ) : mine.length > SHOWN ? (
        <button
          type="button"
          onClick={() => setAll(!all)}
          className="cursor-pointer rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          {all ? "Show less" : "Show all"}
        </button>
      ) : null}
      {problem ? (
        <p role="alert" className="px-2 pt-1 text-destructive-foreground text-xs">
          {problem}
        </p>
      ) : null}
      <RemoveApp
        app={removed}
        close={() => setRemoved(null)}
        onRemoved={() => removed && leave(removed.id)}
      />
    </section>
  );
}
