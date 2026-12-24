import { invoke, isTauri } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import * as v from "valibot";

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
const opening = new Map<AppId, Promise<boolean>>();

function publish(next: Partial<Snapshot>) {
  const merged = { ...snapshot, ...next };
  if (JSON.stringify(merged) === JSON.stringify(snapshot)) return;
  snapshot = merged;
  for (const listener of listeners) listener();
}

async function load() {
  try {
    publish({ apps: v.parse(apps, await ask({ method: "apps" })), problem: null });
  } catch (error) {
    publish({ problem: describe(error) });
  }
}

const loadPages = async () => publish({ pages: v.parse(pages, await invoke("app_pages")) });

/** Only asks again while there is something to follow. */
async function follow(again = false) {
  clearTimeout(timer);
  if (again || snapshot.apps === null) await load();
  await loadPages().catch(() => undefined);
  clearTimeout(timer);
  if (listeners.size === 0) return;
  if (snapshot.apps === null) timer = setTimeout(() => void follow(), RETRY);
  else if (snapshot.pages.length > 0 || opening.size > 0)
    timer = setTimeout(() => void follow(), INTERVAL);
}

/** You may have installed something in the meantime. */
const refresh = () => void load();

function subscribe(listener: () => void) {
  listeners.add(listener);
  // Apps need the window: a browser can show the interface, but not other apps in it.
  if (listeners.size === 1 && isTauri()) {
    window.addEventListener("focus", refresh);
    // What is known may be from long ago.
    void follow(true);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size > 0) return;
    window.removeEventListener("focus", refresh);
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

async function change(call: Call) {
  const reply = await ask(call);
  await load();
  return reply;
}

export type Action = "back" | "forward" | "reload" | "outside" | "close";

export const appPath = (id?: AppId) => (id === undefined ? "/apps" : `/apps?app=${id}`);

export const theApp = {
  /** Takes the ID of an app on offer or a web address. */
  add: async (which: string) =>
    v.parse(appId, await change({ method: "add_app", params: { app: which } })),
  /** Replies with whether it is in the window. Otherwise it is in its own one, or the browser. */
  open: (id: AppId) => {
    // Some sign-ins work once, so two pages must not ask at the same time.
    const already = opening.get(id);
    if (already) return already;
    const opened = invoke<unknown>("open_app", { id })
      .then((inside) => v.parse(v.boolean(), inside))
      .finally(() => {
        opening.delete(id);
        void follow(true);
      });
    opening.set(id, opened);
    void follow();
    return opened;
  },
  /** For a desktop window, "outside" and "close" give it back to the desktop. */
  act: async (id: AppId, action: Action) => {
    await invoke("app_action", { id, action });
    await loadPages();
    if (action === "outside" || action === "close") await load();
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
    await loadPages();
  },
};

/** Where each page should be, and whether the window is being told. */
const places = new Map<AppId, { wanted: Area | null; busy: boolean }>();

/** Moves or hides a page. The window hears the latest place last, whatever order calls arrive in. */
export async function place(id: AppId, area: Area | null) {
  const known = places.get(id);
  if (known) known.wanted = area;
  const entry = known ?? { wanted: area, busy: false };
  places.set(id, entry);
  if (entry.busy) return;
  entry.busy = true;
  try {
    for (let told: Area | null | undefined; told !== entry.wanted;) {
      told = entry.wanted;
      await invoke("place_app", { id, area: told });
    }
  } catch (error) {
    console.error("An app's page did not move.", error);
  } finally {
    entry.busy = false;
  }
}
