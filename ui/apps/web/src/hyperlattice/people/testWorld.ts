import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { EnvironmentId, ServerProvider } from "@t3tools/contracts";

import type { EnvironmentPresentation } from "../../state/environments";
import type { App, Apps, Page } from "../apps/apps";
import type { Links } from "../links";
import type { Message } from "../talk/talks";

/** Stands in for the daemon and the connected environments in browser tests. */
export const calls: { method: string; params?: Record<string, unknown> }[] = [];

export const provider = (instanceId: string, driver: string, rest: Record<string, unknown> = {}) =>
  ({
    instanceId,
    driver,
    enabled: true,
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    models: [],
    slashCommands: [],
    skills: [],
    ...rest,
  }) as unknown as ServerProvider;

const environment = (id: string, label: string, port: number, phase = "connected") =>
  ({
    environmentId: id,
    label,
    displayUrl: `http://localhost:${port}/`,
    connection: { phase, error: null },
  }) as unknown as EnvironmentPresentation;

const project = (environmentId: string, id: string, title: string, repository = "") => ({
  environmentId,
  id,
  title,
  workspaceRoot: `C:/work/${title}`,
  repositoryIdentity: repository === "" ? null : { canonicalKey: repository },
  updatedAt: `2026-12-2${id.length % 10}T10:00:00Z`,
});

const thread = (environmentId: string, id: string, title: string, working: boolean) =>
  ({
    environmentId,
    id,
    title,
    projectId: "p",
    latestRun: working ? { status: "running" } : null,
    runtime: working ? { status: "running", activeRunId: "r" } : null,
    hasPendingApprovals: false,
    hasPendingUserInput: false,
  }) as unknown as EnvironmentThreadShell;

const link = (
  id: string,
  person: string,
  name: string,
  port: number,
  rest: Partial<Links["devices"][number]> = {},
) =>
  ({
    id,
    person: { id: `person-${person}`, name: person },
    name,
    gives: "guest",
    gets: "guest",
    ai: [],
    shares: {},
    online: true,
    origin: `http://localhost:${port}`,
    ...rest,
  }) as Links["devices"][number];

const everyone = () => ({
  links: {
    person: { id: "person-you", name: "Roy" },
    name: "Studio PC",
    paused: false,
    devices: [
      link("sam-mac", "Sam Okafor", "Sam's MacBook Pro", 47431, { ai: ["claudeAgent"] }),
      link("sam-pc", "Sam Okafor", "Sam's desktop", 47432, { ai: ["claudeAgent"], online: false }),
      link("ana", "Ana", "ana-laptop", 47433, { gives: "none" }),
      link(
        "max",
        "Maximiliana Featherstonehaugh-Cholmondeley",
        "maximiliana-workstation-basement",
        47434,
      ),
      link("ivo", "Ivo Brandt", "ivo-pc", 47435, { online: false }),
      link("lee", "Lee", "lee-laptop", 47436, { gets: "none", ai: ["codex"] }),
    ],
    invites: [],
  } as unknown as Links,
  environments: [
    environment("here", "Studio PC", 4000),
    environment("sam-mac", "Sam's MacBook Pro", 47431),
    environment("ana", "ana-laptop", 47433),
    environment("max", "maximiliana-workstation-basement", 47434),
    environment("ivo", "ivo-pc", 47435, "offline"),
  ],
  projects: [
    project("here", "p1", "hyperlattice", "github.com/roy/hyperlattice"),
    project("here", "p22", "notes"),
    project("sam-mac", "s1", "hyperlattice", "github.com/roy/hyperlattice"),
    project("sam-mac", "s22", "field-guide"),
    project("ana", "a1", "garden-planner"),
    project("max", "m1", "a-very-long-project-name-that-never-ends"),
  ],
  threads: [
    thread("here", "t1", "Fix the login redirect", false),
    thread("sam-mac", "t2", "Rewrite the map tiles", true),
    thread("sam-mac", "t3", "Check why exports of the field guide lose their page numbers", true),
  ],
  providers: new Map([
    [
      "here",
      [
        provider("claudeAgent", "claudeAgent", {
          displayName: "Claude",
          auth: { status: "authenticated", label: "Claude Max", email: "roy@example.com" },
        }),
        provider("codex", "codex", {
          displayName: "Codex",
          auth: { status: "authenticated", label: "ChatGPT Plus" },
        }),
        provider("claude_work", "claudeAgent", {
          displayName: "Claude Work",
          accentColor: "#2563eb",
          auth: { status: "unauthenticated" },
        }),
        provider("cursor", "cursor", { displayName: "Cursor" }),
        provider("opencode", "opencode", { displayName: "OpenCode", enabled: false }),
      ],
    ],
    [
      "sam-mac",
      [
        provider("claudeAgent", "claudeAgent", { displayName: "Claude" }),
        provider("codex", "codex", { displayName: "Codex" }),
      ],
    ],
    ["ana", []],
    ["max", [provider("codex", "codex", { displayName: "Codex" })]],
  ]) as unknown as ReadonlyMap<EnvironmentId, readonly ServerProvider[]>,
});

export let world = everyone();

export function reset(change: (next: ReturnType<typeof everyone>) => void = () => {}) {
  calls.length = 0;
  world = everyone();
  change(world);
}

export const primary = "here" as EnvironmentId;

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

export const message = (
  id: string,
  text: string,
  minutes: number,
  rest: Partial<Message> = {},
): Message =>
  ({
    id,
    text,
    at: ago(minutes),
    mine: false,
    reply_to: null,
    read: true,
    delivered: true,
    ...rest,
  }) as Message;

/** What the daemon keeps of the messages with each person. */
const messages = new Map<string, Message[]>();
let version = 1;
let news = Promise.withResolvers<void>();

export function setMessages(person: string, list: Message[]) {
  if (list.length === 0) messages.delete(person);
  else messages.set(person, list);
  version += 1;
  news.resolve();
  news = Promise.withResolvers();
}

const nameOf = (id: string) =>
  world.links.devices.find((device) => device.person.id === id)?.person.name;

const app = (id: string, name: string, rest: Partial<App> = {}) =>
  ({
    id,
    name,
    site: `${id}.example.com`,
    installed: true,
    get: null,
    serves: false,
    ...rest,
  }) as App;

const everyApp = () => ({
  apps: {
    mine: [
      app("claude", "Claude"),
      // An older daemon says nothing about windows.
      app("orca", "Orca", { site: null, serves: true }),
      app("cursor", "Cursor", { site: null, window: true, running: true }),
    ],
    more: [
      app("zed", "Zed", { site: null, window: true, running: false }),
      app("devin", "Devin", { site: null, window: true, running: true }),
      app("other", "Other", { site: null, installed: false, get: "https://other.example.com/get" }),
    ],
  } as Apps,
  pages: [] as Page[],
  /** What the window was asked to do with apps, in order. */
  asked: [] as { command: string; [key: string]: unknown }[],
  /** Makes opening an app fail with this. */
  failure: null as string | null,
  /** Whether apps open in the window, and not in the browser. */
  inside: true,
});
/** The apps, and the pages of them that the window has. */
export let shelf = everyApp();

export function resetApps(change: (next: ReturnType<typeof everyApp>) => void = () => {}) {
  shelf = everyApp();
  change(shelf);
}

const byId = (id: string) => (entry: { id: string }) => entry.id === id;

/** What the window itself does. */
const commands: Record<string, (args: never) => unknown> = {
  app_pages: () => shelf.pages,
  open_app: ({ id }: { id: Page["id"] }) => {
    if (shelf.failure !== null) throw shelf.failure;
    if (shelf.inside && !shelf.pages.some(byId(id))) {
      const opened = shelf.apps.mine.find(byId(id));
      const site = opened?.window ? null : (opened?.site ?? "127.0.0.1:6768");
      shelf.pages = [...shelf.pages, { id, site, secure: true, loading: false }];
      if (opened?.window) opened.running = true;
    }
    return shelf.inside;
  },
  app_action: ({ id, action }: { id: string; action: string }) => {
    const released = shelf.apps.mine.find(byId(id))?.window && action === "outside";
    if (action === "close" || released) {
      shelf.pages = shelf.pages.filter((page) => page.id !== id);
    }
    return null;
  },
  place_app: () => null,
  forget_app: ({ id }: { id: string }) => {
    shelf.pages = shelf.pages.filter((page) => page.id !== id);
    return null;
  },
};

const answers: Record<string, (params: never) => unknown> = {
  machines: () => [
    { id: "mac", owner: "Sam", name: "Studio", online: true },
    { id: "away", name: "Laptop", online: false },
  ],
  threads: () => [
    {
      id: "idle",
      machine: "mac",
      native_id: "outside",
      title: "Old run",
      state: "idle",
      tool: "codex",
    },
    {
      id: "child",
      machine: "mac",
      native_id: "child",
      title: "Delegated work",
      state: "working",
      tool: "codex",
      is_subagent: true,
    },
    {
      id: "offline",
      machine: "away",
      native_id: "other",
      title: "Offline run",
      state: "working",
      tool: "codex",
    },
    {
      id: "blocked",
      machine: "mac",
      native_id: "wait",
      title: "Needs a person",
      state: "blocked",
      tool: "codex",
    },
    {
      id: "external",
      machine: "mac",
      native_id: "outside",
      title: "Review the build",
      state: "working",
      tool: "codex",
    },
    {
      id: "duplicate",
      machine: "mac",
      native_id: "outside",
      title: "Duplicate session",
      state: "working",
      tool: "codex",
    },
    {
      id: "native",
      machine: "mac",
      native_id: "t2",
      title: "Rewrite the map tiles",
      state: "working",
      tool: "codex",
    },
  ],
  chat: () => ({ version: "1", items: [{ kind: "user", text: "Review the release", seq: 1 }] }),
  apps: () => shelf.apps,
  add_app: ({ app: which }: { app: string }) => {
    const offered = shelf.apps.more.find(byId(which));
    if (!offered && !which.includes(".")) throw "This is not a web address.";
    const added = offered ?? app("web-1", which, { site: which });
    shelf.apps = {
      mine: [...shelf.apps.mine, added],
      more: shelf.apps.more.filter((other) => other !== offered),
    };
    return added.id;
  },
  remove_app: ({ id }: { id: string }) => {
    shelf.apps = { ...shelf.apps, mine: shelf.apps.mine.filter((other) => other.id !== id) };
    return null;
  },
  links: () => world.links,
  invite_device: ({ access }: { access: string }) => ({
    id: "invite",
    access,
    expires_at: "2026-12-23T10:00:00Z",
    link: "hyperlattice://join/kq8w2nq0v7z1c5m4x9b3h6t8y2r7p5d1",
  }),
  read_invite: ({ link: given }: { link: string }) => {
    if (!given.startsWith("hyperlattice://join/")) throw new Error("unreadable");
    return {
      person: "Sam Okafor",
      device: "Sam's MacBook Pro",
      access: given.endsWith("own") ? "owner" : "guest",
    };
  },
  share_ai: ({ devices, ai }: { devices: string[]; ai: string[] }) => {
    world.links = {
      ...world.links,
      devices: world.links.devices.map((entry) =>
        devices.includes(entry.id) ? { ...entry, ai } : entry,
      ),
    };
    return null;
  },
  talks: async ({ seen }: { seen: number | null }) => {
    if (seen === version) await news.promise;
    return {
      version,
      talks: [...messages].map(([id, list]) => {
        const fresh = list.filter(({ read }) => !read).toReversed();
        return {
          person: { id, name: nameOf(id) ?? "Someone who left" },
          connected: nameOf(id) !== undefined,
          last: list.at(-1) ?? null,
          unread: fresh.length,
          fresh,
        };
      }),
    };
  },
  talk: ({ person, thread, limit }: { person: string; thread: string | null; limit: number }) => {
    const list = messages.get(person) ?? [];
    if (thread) {
      return {
        messages: list.filter(({ id, reply_to }) => id === thread || reply_to === thread),
        more: false,
      };
    }
    const roots = list.filter(({ reply_to }) => !list.some(({ id }) => id === reply_to));
    return {
      messages: roots
        .slice(-limit)
        .flatMap((root) => [root, ...list.filter(({ reply_to }) => reply_to === root.id)]),
      more: roots.length > limit,
    };
  },
  tell: (sent: { person: string; id: string; text: string; reply_to: Message["reply_to"] }) => {
    const { person, id, text, reply_to } = sent;
    const own = message(id, text, 0, { mine: true, delivered: false, reply_to });
    setMessages(person, [...(messages.get(person) ?? []), own]);
    return null;
  },
  heard: ({ messages: ids }: { messages: string[] }) => {
    for (const [person, list] of [...messages]) {
      setMessages(
        person,
        list.map((entry) => (ids.includes(entry.id) ? { ...entry, read: true } : entry)),
      );
    }
    return null;
  },
  end_talk: ({ person }: { person: string }) => {
    setMessages(person, []);
    return null;
  },
  pause: ({ paused }: { paused: boolean }) => {
    world.links = { ...world.links, paused };
    return null;
  },
};

/** Answers the app's calls to the desktop side. */
export const install = () =>
  Object.assign(window, {
    isTauri: true,
    __TAURI_INTERNALS__: {
      invoke: async (command: string, args: { call?: (typeof calls)[number] }) => {
        if (command !== "links" || !args.call) {
          if (!(command in commands)) return null;
          if (command !== "app_pages") shelf.asked.push({ command, ...args });
          return commands[command]?.(args as never) ?? null;
        }
        if (!["links", "talks", "talk", "apps"].includes(args.call.method)) calls.push(args.call);
        return answers[args.call.method]?.((args.call.params ?? {}) as never) ?? null;
      },
    },
  });
