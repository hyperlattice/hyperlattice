import { invoke, isTauri } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import * as v from "valibot";
import { create } from "zustand";
import { persist } from "zustand/middleware";

import { describe } from "../links";
import type { Area } from "./place";

const appId = v.pipe(v.string(), v.brand("AppId"));
export type AppId = v.InferOutput<typeof appId>;

const app = v.object({
  id: appId,
  name: v.string(),
  /** The site that it is on. A program on this computer has none. */
  site: v.nullable(v.string()),
  /** A program can only be opened once it is on this computer. */
  installed: v.boolean(),
  /** Where to get it, if it isn't installed and there is such a place. */
  get: v.nullable(v.string()),
  /** Its program is started here for it. Quitting ends that, with every agent in it. */
  serves: v.boolean(),
  /** Its program is open now, here or in its own window. */
  running: v.optional(v.boolean(), false),
  /** It is its own desktop window, which is laid into this one. It isn't a page. */
  window: v.optional(v.boolean(), false),
  terminal: v.optional(v.boolean()),
  /** It can be asked for a new thread, and not only be opened. */
  starts: v.optional(v.boolean(), false),
  /** It can be asked for one of its threads. */
  threads: v.optional(v.boolean(), false),
});
export type App = v.InferOutput<typeof app>;

const apps = v.object({
  mine: v.array(app),
  /** Those on this computer that you can add. */
  more: v.array(app),
});
export type Apps = v.InferOutput<typeof apps>;

/** An app's page that is open, shown or not. See `Page` in apps/desktop/src-tauri/src/apps.rs. */
const page = v.object({
  id: appId,
  /** Whose page it is now. You may have followed a link to somewhere else. */
  site: v.nullable(v.string()),
  secure: v.boolean(),
  loading: v.boolean(),
});
export type Page = v.InferOutput<typeof page>;
const pages = v.array(page);

/** See `Call` in crates/daemon/src/protocol.rs. */
type Call =
  | { method: "apps" }
  | { method: "add_app"; params: { app: string } }
  | { method: "remove_app"; params: { id: AppId } }
  | { method: "quit_app"; params: { id: AppId } };

const ask = (call: Call) => invoke<unknown>("links", { call });

type Snapshot = {
  /** `null` until they are known, and always in a browser. */
  apps: Apps | null;
  pages: readonly Page[];
  /** Why the apps can't be read now. */
  problem: string | null;
};

const INTERVAL = 1000;
const RETRY = 5000;
let snapshot: Snapshot = { apps: null, pages: [], problem: null };
let timer: ReturnType<typeof setTimeout> | undefined;
const listeners = new Set<() => void>();
const opening = new Map<AppId, { asked: string; done: Promise<boolean> }>();

function publish(next: Partial<Snapshot>) {
  snapshot = { ...snapshot, ...next };
  for (const listener of listeners) listener();
}

// Focus and mounting can coincide. Share their scan, but always read after a mutation.
let scanning: Promise<void> | undefined;
function load(fresh = false): Promise<void> {
  if (!fresh && scanning) return scanning;
  const scan: Promise<void> = ask({ method: "apps" })
    .then((reply) => {
      if (scan !== scanning) return;
      const next = v.parse(apps, reply);
      if (snapshot.problem === null && JSON.stringify(next) === JSON.stringify(snapshot.apps)) {
        return;
      }
      publish({ apps: next, problem: null });
    })
    .catch((error) => {
      if (scan !== scanning) return;
      const problem = describe(error);
      if (snapshot.problem !== problem) publish({ problem });
    })
    .finally(() => {
      if (scan === scanning) scanning = undefined;
    });
  scanning = scan;
  return scan;
}

// The one-second poll needs only the open pages, never a serialized copy of the catalog.
let latestPages = 0;
async function loadPages() {
  const request = ++latestPages;
  const reply = await invoke("app_pages");
  if (request !== latestPages) return;
  const next = v.parse(pages, reply);
  if (
    next.length === snapshot.pages.length &&
    next.every(({ id, site, secure, loading }, index) => {
      const old = snapshot.pages[index];
      return (
        old?.id === id && old.site === site && old.secure === secure && old.loading === loading
      );
    })
  ) {
    return;
  }
  publish({ pages: next });
}

/** Only asks again while there is something to follow. */
async function follow(catalog: "initial" | "changed" | "poll" = "poll") {
  clearTimeout(timer);
  await Promise.all([
    catalog !== "poll" || snapshot.apps === null ? load(catalog === "changed") : undefined,
    loadPages().catch(() => undefined),
  ]);
  clearTimeout(timer);
  if (listeners.size === 0 || document.hidden) return;
  if (snapshot.apps === null) timer = setTimeout(() => void follow(), RETRY);
  else if (snapshot.pages.length > 0 || opening.size > 0)
    timer = setTimeout(() => void follow(), INTERVAL);
}

/** You may have installed something in the meantime. */
const refresh = () => void load();
/** Nobody sees the pages change while the window is hidden. */
const shown = () => {
  if (document.hidden) clearTimeout(timer);
  else void follow();
};

function subscribe(listener: () => void) {
  listeners.add(listener);
  // Apps need the window: a browser can show the interface, but not other apps in it.
  if (listeners.size === 1 && isTauri()) {
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", shown);
    // What is known may be from long ago.
    void follow("initial");
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size > 0) return;
    window.removeEventListener("focus", refresh);
    document.removeEventListener("visibilitychange", shown);
    clearTimeout(timer);
  };
}

/** The desktop apps, open ones first, and apart from them the web addresses that you added. */
export function shelves({ mine, more }: Apps) {
  const programs = [...mine, ...more].filter(({ site }) => site === null);
  return {
    programs: [
      ...programs.filter(({ running }) => running),
      ...programs.filter(({ running }) => !running),
    ],
    sites: [...mine, ...more].filter(({ site }) => site !== null),
  };
}

export const useApps = () => useSyncExternalStore(subscribe, () => snapshot);

export const useDefaultAde = create<{ id: AppId | null }>()(
  persist((): { id: AppId | null } => ({ id: null }), { name: "hyperlattice:default-ade" }),
);

export const canDefault = (app: App) => app.installed && !app.terminal && app.site === null;

declare module "@tanstack/react-router" {
  interface HistoryState {
    adeThread?: { path: string; title: string };
  }
}

/** Only a fresh local, matching session can supply a deep link. Never turn a thread
 * selection into a request for a new conversation, or send its folder to another app. */
export function defaultDestination(source?: { appId: AppId | null; nativeId?: string }) {
  const { id } = useDefaultAde.getState();
  if (!id || !isTauri() || snapshot.problem !== null) return null;
  const app = snapshot.apps?.mine.find((item) => item.id === id && canDefault(item));
  if (!app) return null;
  const native = source?.appId === id ? source.nativeId : undefined;
  return appPath(id, {
    thread: app.threads && native && /^[a-f0-9-]{9,64}$/i.test(native) ? native : undefined,
  });
}

async function change(call: Call) {
  const reply = await ask(call);
  await load(true);
  return reply;
}

export type Action = "back" | "forward" | "reload" | "outside" | "close" | { zoom: number };

/** What an app should show once it is open. Nothing leaves it as it was. */
export type Ask = {
  /** A new thread, in this folder if the app can be told one. Empty for none. */
  start?: string | undefined;
  /** One of its threads, by the ID that its agent gave it. */
  thread?: string | undefined;
};

export const appPath = (id?: AppId, ask: Ask = {}) =>
  id === undefined
    ? "/apps"
    : `/apps?${new URLSearchParams({
        app: id,
        ...(ask.start === undefined ? {} : { start: ask.start }),
        ...(ask.thread === undefined ? {} : { thread: ask.thread }),
      }).toString()}`;

export const theApp = {
  /** Takes the ID of an app on offer or a web address. */
  add: async (which: string) =>
    v.parse(appId, await change({ method: "add_app", params: { app: which } })),
  /** Keeps one of the apps on offer in the sidebar, if it isn't there yet. */
  keep: async ({ id }: Pick<App, "id">) =>
    snapshot.apps?.mine.some((app) => app.id === id) ? id : theApp.add(id),
  /** Replies with whether it is in the window. Otherwise it is in its own one, or the browser. */
  open: (id: AppId, { start, thread }: Ask = {}): Promise<boolean> => {
    const ask =
      thread !== undefined
        ? { thread: { id: thread } }
        : start !== undefined
          ? { new: { folder: start || null } }
          : null;
    const asked = JSON.stringify(ask);
    // Some sign-ins work once, so two pages must not ask at the same time. Nor may one thread
    // that is asked for become two.
    const already = opening.get(id);
    if (already) {
      if (ask === null || already.asked === asked) return already.done;
      return already.done.catch(() => undefined).then(() => theApp.open(id, { start, thread }));
    }
    const opened = invoke<unknown>("open_app", { id, ask })
      .then((inside) => v.parse(v.boolean(), inside))
      .finally(() => {
        opening.delete(id);
        void follow("changed");
      });
    opening.set(id, { asked, done: opened });
    void follow();
    return opened;
  },
  /** For a desktop window, "outside" and "close" give it back to the desktop. */
  act: async (id: AppId, action: Action) => {
    await invoke("app_action", { id, action });
    await loadPages();
    if (action === "outside" || action === "close") await load(true);
  },
  /** Closes its page, and ends what was started for it. */
  quit: async (id: AppId) => {
    await theApp.act(id, "close");
    await ask({ method: "quit_app", params: { id } });
  },
  /** Also signs you out of it here. */
  remove: async (id: AppId) => {
    await invoke("forget_app", { id });
    await change({ method: "remove_app", params: { id } });
    if (useDefaultAde.getState().id === id) useDefaultAde.setState({ id: null });
    await loadPages();
  },
};

/** Where each page should be, and whether the window is being told. */
const places = new Map<AppId, { wanted: Area | null }>();

/** Moves or hides a page. The window hears the latest place last, whatever order calls arrive in. */
export async function place(id: AppId, area: Area | null) {
  const known = places.get(id);
  if (known) {
    known.wanted = area;
    return;
  }
  const entry = { wanted: area };
  places.set(id, entry);
  try {
    for (let told: Area | null | undefined; told !== entry.wanted;) {
      told = entry.wanted;
      await invoke("place_app", { id, area: told });
    }
  } catch (error) {
    console.error("An app's page did not move.", error);
  } finally {
    places.delete(id);
  }
}
