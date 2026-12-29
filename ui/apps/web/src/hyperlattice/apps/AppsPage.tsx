import { useLocation, useRouter } from "@tanstack/react-router";
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  EllipsisIcon,
  GlobeIcon,
  LockIcon,
  Maximize2Icon,
  Minimize2Icon,
  RatioIcon,
  RotateCwIcon,
  SquarePenIcon,
} from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";

import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../../components/ui/menu";
import { SidebarInset } from "../../components/ui/sidebar";
import { Spinner } from "../../components/ui/spinner";
import { ownsTitleBar } from "../../env";
import { workspaceAreaProps } from "../../lib/workspaceFocus";
import { readLocalApi } from "../../localApi";
import { AppIcon } from "./AppIcon";
import { describe, useAction } from "../links";
import { Hint, Problem } from "../people/parts";
import {
  type Action,
  type App,
  type AppId,
  type Apps,
  type Ask,
  appPath,
  canDefault,
  type Page,
  place,
  shelves,
  theApp,
  useApps,
  useDefaultAde,
} from "./apps";
import { keepPlaced } from "./place";
import { RemoveApp } from "./RemoveApp";

import { SessionView } from "../shell/Sessions";
export type AppsSearch = {
  session?: string | undefined;
  machine?: string | undefined;
  app?: string | undefined;
} & Ask;

export function AppsPage({ search }: { search: AppsSearch }) {
  const { apps, pages, problem } = useApps();
  const source = useLocation({ select: (location) => location.state.adeThread });
  const { history } = useRouter();
  const app = apps?.mine.find(({ id }) => id === search.app);
  const fallback = source && (problem || (apps && (!app || !canDefault(app))));
  useEffect(() => {
    if (source && fallback) history.replace(source.path);
  }, [source, fallback, history]);
  if (fallback) return null;
  if (search.session && search.machine)
    return (
      <SessionView
        key={search.machine + search.session}
        session={search.session}
        machine={search.machine}
      />
    );
  if (app) {
    const page = pages.find(({ id }) => id === app.id);
    return app.installed ? (
      <Open key={app.id} app={app} page={page} start={search.start} thread={search.thread} />
    ) : (
      <Missing app={app} />
    );
  }
  return (
    <Shell>
      <Header>
        <h1 className="font-semibold text-sm">Apps</h1>
      </Header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-md px-4 py-10">
          {apps ? <Choose apps={apps} /> : <Hint>{problem ?? "Looking for your apps…"}</Hint>}
        </div>
      </div>
    </Shell>
  );
}

const Shell = ({ children, expanded }: { children: ReactNode; expanded?: boolean }) => (
  <SidebarInset
    {...workspaceAreaProps("apps", 1)}
    style={expanded ? { position: "fixed", inset: 0, zIndex: 30, margin: 0 } : undefined}
    className="h-dvh min-h-0 overflow-hidden overscroll-y-none"
  >
    <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">{children}</div>
  </SidebarInset>
);

const Header = ({ children }: { children: ReactNode }) => (
  <WorkspacePageHeader electron={ownsTitleBar} className="gap-1 border-b sm:gap-2">
    {children}
  </WorkspacePageHeader>
);

const get = async (address: string) => readLocalApi()?.shell.openExternal(address);

/** With `start`, the apps that can are asked for a new thread, in that folder unless it is empty. */
export function Choose({ apps, start }: { apps: Apps; start?: string }) {
  const { history } = useRouter();
  const { busy, problem, run } = useAction();
  const { programs, sites } = shelves(apps);
  const add = (which: string) =>
    void run(async () => history.push(appPath(await theApp.add(which))));
  const open = (app: App) =>
    void run(async () =>
      history.push(appPath(await theApp.keep(app), app.starts ? { start } : {})),
    );
  const row = (app: App) => {
    const kept = apps.mine.includes(app);
    const from = kept || app.installed ? null : app.get;
    return (
      <Row
        key={app.id}
        app={app}
        label={
          from !== null
            ? `Get ${app.name}`
            : start !== undefined && app.starts
              ? `New thread in ${app.name}`
              : `Open ${app.name}`
        }
        disabled={busy}
        onClick={() => {
          if (from !== null) void run(() => get(from));
          else open(app);
        }}
      >
        {app.running ? (
          <span className="flex shrink-0 items-center gap-1.5 text-muted-foreground text-xs">
            <span aria-hidden className="size-1.5 rounded-full bg-success" />
            Open now
          </span>
        ) : from === null ? null : (
          <span className="shrink-0 text-muted-foreground text-xs">Get it</span>
        )}
      </Row>
    );
  };
  return (
    <>
      <h2 className="font-medium text-sm">Your apps</h2>
      <Hint>
        {programs.length > 0
          ? "Choose an app to open it and keep it in the sidebar."
          : "None of the apps that work here is installed on this computer."}
      </Hint>
      {start === undefined ? <DefaultAde apps={apps} /> : null}
      <Rows title="On this computer">{programs.map(row)}</Rows>
      <Rows title="Web addresses">{sites.map(row)}</Rows>
      <AddAddress busy={busy} add={add} />
      <div className="pt-2 empty:hidden">
        <Problem>{problem}</Problem>
      </div>
    </>
  );
}

function DefaultAde({ apps }: { apps: Apps }) {
  const id = useDefaultAde((state) => state.id);
  const choices = [...apps.mine, ...apps.more].filter(canDefault);
  const { busy, problem, run } = useAction();
  if (!choices.length && !id) return null;
  return (
    <div className="mt-4 space-y-1.5 rounded-lg border p-3">
      <label className="flex items-center justify-between gap-2 text-sm font-medium">
        Default ADE
        <select
          className="max-w-[60%] rounded-md border bg-background px-2 py-1 text-sm"
          disabled={busy}
          value={id ?? ""}
          onChange={(event) => {
            const choice = choices.find((app) => app.id === event.currentTarget.value);
            void run(async () => {
              useDefaultAde.setState({ id: choice ? await theApp.keep(choice) : null });
            });
          }}
        >
          <option value="">Hyperlattice</option>
          {id && !choices.some((app) => app.id === id) ? (
            <option value={id} disabled>
              Unavailable
            </option>
          ) : null}
          {choices.map((app) => (
            <option key={app.id} value={app.id}>
              {app.name}
            </option>
          ))}
        </select>
      </label>
      <Hint>
        Click a local thread to open your preferred agent development environment. Compatible
        sessions open directly. Otherwise use View thread to read it here.
      </Hint>
      <Problem>{problem}</Problem>
    </div>
  );
}

// Keep typing local so it doesn't redraw every app and icon.
function AddAddress({ busy, add }: { busy: boolean; add: (address: string) => void }) {
  const [address, setAddress] = useState("");
  return (
    <form
      className="flex items-center gap-2 pt-6"
      onSubmit={(event) => {
        event.preventDefault();
        if (!busy && address.trim()) add(address.trim());
      }}
    >
      <Input
        aria-label="Web address"
        placeholder="Or a web address, such as localhost:3000"
        autoComplete="off"
        autoCapitalize="none"
        inputMode="url"
        spellCheck={false}
        value={address}
        onChange={(event) => setAddress(event.currentTarget.value)}
      />
      <Button type="submit" variant="outline" disabled={busy || address.trim() === ""}>
        Add
      </Button>
    </form>
  );
}

const Rows = ({ title, children }: { title: string; children: ReactNode[] }) =>
  children.length > 0 ? (
    <section aria-label={title} className="pt-6">
      <h3 className="px-2 pb-1 font-medium text-muted-foreground text-xs">{title}</h3>
      <ul>{children}</ul>
    </section>
  ) : null;

const Row = ({
  app,
  label,
  disabled = false,
  onClick,
  children,
}: {
  app: App;
  label: string;
  disabled?: boolean;
  onClick: () => void;
  children?: ReactNode;
}) => (
  <li>
    <button
      type="button"
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
      className="flex w-full cursor-pointer items-center gap-3 rounded-lg px-2 py-2 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-default disabled:opacity-60"
    >
      <AppIcon app={app} className="size-9 shrink-0 rounded-[28%]" />
      <span className="min-w-0 flex-1">
        <span className="block truncate font-medium text-sm">{app.name}</span>
        {app.site === null && app.installed && !app.terminal ? null : (
          <span className="block truncate text-muted-foreground text-xs">
            {app.site ?? (app.installed ? "Opens in a terminal" : "Not installed")}
          </span>
        )}
      </span>
      {children}
    </button>
  </li>
);

/** Fills the page while there is nothing else to see in it. */
const Notice = ({ app, children }: { app: App; children: ReactNode }) => (
  <div className="flex h-full flex-col items-center justify-center gap-3 px-6 text-center">
    <AppIcon app={app} className="size-12 rounded-[28%]" />
    {children}
  </div>
);

function Missing({ app }: { app: App }) {
  const { history } = useRouter();
  const [asked, setAsked] = useState(false);
  const { get: from } = app;
  const { problem, run } = useAction();
  return (
    <Shell>
      <Header>
        <AppIcon app={app} className="size-6 shrink-0 rounded-[28%]" />
        <h1 className="truncate font-semibold text-sm">{app.name}</h1>
      </Header>
      <Notice app={app}>
        <p className="font-medium text-sm">{app.name} isn't installed on this computer</p>
        <Hint>Install it, then come back to this window.</Hint>
        <div className="flex gap-2">
          {from === null ? null : (
            <Button onClick={() => void run(() => get(from))}>Get {app.name}</Button>
          )}
          <Button variant="outline" onClick={() => setAsked(true)}>
            Remove…
          </Button>
        </div>
        <Problem>{problem}</Problem>
      </Notice>
      <RemoveApp
        app={asked ? app : null}
        close={() => setAsked(false)}
        onRemoved={() => history.push("/apps")}
      />
    </Shell>
  );
}

type Opening = { at: "opening" | "inside" | "outside" } | { at: "failed"; why: string };

const RATIOS = [
  ["Fit available space", 0],
  ["16:9", 16 / 9],
  ["4:3", 4 / 3],
  ["1:1", 1],
  ["9:16", 9 / 16],
] as const;

function Open({ app, page, start, thread }: { app: App; page: Page | undefined } & Ask) {
  const { history } = useRouter();
  const source = useLocation({ select: (location) => location.state.adeThread });
  const [expanded, setExpanded] = useState(false);
  const [ratio, setRatio] = useState(0);
  const preferred = useDefaultAde((state) => state.id === app.id);
  useEffect(() => {
    if (!expanded) return;
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) setExpanded(false);
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [expanded]);
  const [state, setState] = useState<Opening>({ at: "opening" });
  const [attempt, setAttempt] = useState(0);
  const [asked, setAsked] = useState(false);
  const { problem, run } = useAction();
  const { id, name, site, serves, running, window: isWindow } = app;
  const cleared = useRef(false);
  /** What it was asked for and has not done yet, for another try. */
  const wanted = useRef<Ask>({});
  const turn = useRef(0);
  useEffect(() => {
    const asks = start !== undefined || thread !== undefined;
    // The address only lost what it asked for, below. The answer is still to come.
    if (!asks && cleared.current) {
      cleared.current = false;
      return;
    }
    if (asks) wanted.current = { start, thread };
    const mine = ++turn.current;
    setState({ at: "opening" });
    // Twice the same at once is one request, see `theApp.open`.
    theApp.open(id, wanted.current).then(
      (inside) => {
        if (mine !== turn.current) return;
        wanted.current = {};
        setState({ at: inside ? "inside" : "outside" });
      },
      (error: unknown) => mine === turn.current && setState({ at: "failed", why: describe(error) }),
    );
    if (!asks) return;
    // It can take long to open. Leaving and coming back must not ask for one more.
    cleared.current = true;
    history.replace(appPath(id), source ? { adeThread: source } : {});
  }, [id, attempt, start, thread, history, source]);
  const again = () => setAttempt((before) => before + 1);
  const act = (action: Action) => void run(() => theApp.act(id, action));
  const isOpen = page !== undefined;
  return (
    <Shell expanded={expanded && state.at === "inside"}>
      <Header>
        {source ? (
          <Button
            size="sm"
            variant="outline"
            title={source.title}
            onClick={() => history.push(source.path)}
          >
            <ArrowLeftIcon /> View thread
          </Button>
        ) : isWindow ? (
          <AppIcon app={app} className="size-6 shrink-0 rounded-[28%]" />
        ) : (
          <div className="flex shrink-0 items-center">
            <Tool label="Back" disabled={!isOpen} onClick={() => act("back")}>
              <ArrowLeftIcon />
            </Tool>
            <Tool label="Forward" disabled={!isOpen} onClick={() => act("forward")}>
              <ArrowRightIcon />
            </Tool>
            <Tool label="Reload" disabled={!isOpen} onClick={() => act("reload")}>
              <RotateCwIcon />
            </Tool>
          </div>
        )}
        <h1 className="truncate font-semibold text-sm">{name}</h1>
        {source ? (
          <span className="truncate text-xs text-muted-foreground">{source.title}</span>
        ) : null}
        {site !== null && page?.site ? <Whose page={page} /> : null}
        {page?.loading ? <Spinner size="sm" tone="muted" className="shrink-0" /> : null}
        <span className="flex-1" />
        {!app.terminal && state.at === "inside" ? (
          <>
            <Menu>
              <MenuTrigger
                render={
                  <Button size="icon-sm" variant="ghost" aria-label="App size" title="App size" />
                }
              >
                <RatioIcon />
              </MenuTrigger>
              <MenuPopup align="end">
                {RATIOS.map(([label, value]) => (
                  <MenuItem key={label} onClick={() => setRatio(value)}>
                    {label}
                    {ratio === value ? " ✓" : ""}
                  </MenuItem>
                ))}
                {isWindow ? null : (
                  <>
                    <MenuSeparator />
                    {[0.67, 0.8, 1, 1.25].map((zoom) => (
                      <MenuItem key={zoom} onClick={() => act({ zoom })}>
                        Zoom {Math.round(zoom * 100)}%
                      </MenuItem>
                    ))}
                  </>
                )}
              </MenuPopup>
            </Menu>
            <Tool
              label={expanded ? "Restore app" : "Expand app"}
              disabled={false}
              onClick={() => setExpanded(!expanded)}
            >
              {expanded ? <Minimize2Icon /> : <Maximize2Icon />}
            </Tool>
          </>
        ) : null}
        {app.starts ? (
          <Tool
            label={`New thread in ${name}`}
            disabled={state.at === "opening"}
            onClick={() => history.push(appPath(id, { start: "" }))}
          >
            <SquarePenIcon />
          </Tool>
        ) : null}
        <Menu>
          <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label="App options" />}>
            <EllipsisIcon />
          </MenuTrigger>
          <MenuPopup align="end">
            {canDefault(app) ? (
              <MenuItem onClick={() => useDefaultAde.setState({ id: preferred ? null : id })}>
                {preferred ? "Use Hyperlattice for threads" : "Set as default ADE"}
              </MenuItem>
            ) : null}
            {app.terminal ? null : isWindow ? (
              <MenuItem
                disabled={!isOpen}
                onClick={() =>
                  void run(() => theApp.act(id, "outside")).then(
                    (done) => done && setState({ at: "outside" }),
                  )
                }
              >
                Move out
              </MenuItem>
            ) : (
              <>
                {site === null ? null : (
                  <MenuItem disabled={!isOpen} onClick={() => act("outside")}>
                    Open in browser
                  </MenuItem>
                )}
                <MenuItem
                  disabled={!isOpen}
                  onClick={() => {
                    history.push("/apps");
                    void theApp.quit(id).catch((error: unknown) => console.error(error));
                  }}
                >
                  {serves ? "Quit, and stop its agents" : "Close"}
                </MenuItem>
              </>
            )}
            {app.terminal ? null : <MenuSeparator />}
            <MenuItem variant="destructive" onClick={() => setAsked(true)}>
              Remove…
            </MenuItem>
          </MenuPopup>
        </Menu>
      </Header>
      {problem ? (
        <div className="border-b px-4 py-1.5">
          <Problem>{problem}</Problem>
        </div>
      ) : null}
      <Slot id={id} ratio={state.at === "inside" ? ratio : 0} hidden={state.at === "failed"}>
        <Notice app={app}>
          {state.at === "failed" ? (
            <>
              <Problem>{state.why}</Problem>
              <Button variant="outline" onClick={again}>
                Try again
              </Button>
            </>
          ) : state.at === "outside" ? (
            <>
              <Hint>
                {app.terminal
                  ? `Started ${name} in a terminal.`
                  : isWindow
                    ? `${name} is open in its own window.`
                    : `${name} is open in your browser.`}
              </Hint>
              <Button variant="outline" onClick={again}>
                {isWindow && !app.terminal ? "Show it here" : "Open it again"}
              </Button>
            </>
          ) : state.at === "opening" ? (
            <Hint>
              {serves
                ? `Starting ${name}. This can take a minute.`
                : isWindow && !running
                  ? `Starting ${name}…`
                  : `Opening ${name}…`}
            </Hint>
          ) : (
            // Seen while a menu or a dialog is on top of the page.
            <>
              <Hint>{name}</Hint>
              {isWindow && !isOpen ? (
                <Button variant="outline" onClick={again}>
                  Show it here
                </Button>
              ) : null}
            </>
          )}
        </Notice>
      </Slot>
      <RemoveApp
        app={asked ? app : null}
        close={() => setAsked(false)}
        onRemoved={() => history.push("/apps")}
      />
    </Shell>
  );
}

/** Says whose page you are on, because it can lead elsewhere and ask for a password there. */
const Whose = ({ page: { site, secure } }: { page: Page }) => (
  <span className="flex min-w-0 items-center gap-1 text-muted-foreground text-xs">
    {secure ? (
      <LockIcon aria-label="Encrypted" className="size-3 shrink-0" />
    ) : (
      <GlobeIcon aria-label="Not encrypted" className="size-3 shrink-0" />
    )}
    <span className="truncate">{site}</span>
  </span>
);

/** Its tooltip is the system's own, which shows above an app's page. */
const Tool = ({
  label,
  disabled,
  onClick,
  children,
}: {
  label: string;
  disabled: boolean;
  onClick: () => void;
  children: ReactNode;
}) => (
  <Button
    size="icon-sm"
    variant="ghost"
    aria-label={label}
    title={label}
    disabled={disabled}
    onClick={onClick}
  >
    {children}
  </Button>
);

/** The room for an app's page. The window lays the page over it. */
function Slot({
  id,
  ratio,
  hidden,
  children,
}: {
  id: AppId;
  ratio: number;
  hidden: boolean;
  children: ReactNode;
}) {
  const slot = useRef<HTMLDivElement>(null);
  useEffect(
    () =>
      slot.current && !hidden
        ? keepPlaced(slot.current, (area) => void place(id, area))
        : undefined,
    [id, hidden],
  );
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center bg-muted/40 [container-type:size]">
      <div
        ref={slot}
        data-app-slot={id}
        className="size-full min-h-0 min-w-0 overflow-hidden bg-background"
        style={
          ratio
            ? {
                width: `min(100cqw, ${100 * ratio}cqh)`,
                height: `min(100cqh, ${100 / ratio}cqw)`,
              }
            : undefined
        }
      >
        {children}
      </div>
    </div>
  );
}
