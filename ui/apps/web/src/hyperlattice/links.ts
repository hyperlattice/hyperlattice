import { promptLinkAppPath } from "@t3tools/shared/promptLinks";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { useState, useSyncExternalStore } from "react";
import * as v from "valibot";

const access = v.picklist(["none", "guest", "owner"]);
/** What a linked device may do on another one: nothing, use its shared projects, or everything. */
export type Access = v.InferOutput<typeof access>;

const person = v.object({ id: v.string(), name: v.string() });
const deviceId = v.pipe(v.string(), v.brand("DeviceId"));
export type DeviceId = v.InferOutput<typeof deviceId>;
const inviteId = v.pipe(v.string(), v.brand("InviteId"));
export type InviteId = v.InferOutput<typeof inviteId>;

const share = v.object({
  since: v.string(),
  past: v.boolean(),
  show: v.array(v.string()),
  hide: v.array(v.string()),
});
/** How much of a project someone sees: nothing, its threads from now on, or all of them. */
export type Sees = "nothing" | "new" | "all";

const linkedDevice = v.object({
  id: deviceId,
  person,
  name: v.string(),
  /** What it may do here. */
  gives: access,
  /** What this device may do there. */
  gets: access,
  /** This device's agents (provider instance IDs) that it may run here, on your usage. */
  ai: v.optional(v.array(v.string()), []),
  /** What it sees here, by project. `seesThread` reads it. */
  shares: v.optional(v.record(v.string(), share), {}),
  online: v.boolean(),
  /** Where its server answers on this computer. */
  origin: v.string(),
});
export type LinkedDevice = v.InferOutput<typeof linkedDevice>;

const invite = v.object({
  id: inviteId,
  access,
  expires_at: v.string(),
  /** Only known when it is made. */
  link: v.nullable(v.string()),
});
export type Invite = v.InferOutput<typeof invite>;

const links = v.object({
  /** You and this device, as others see them. */
  person,
  picture: v.nullish(v.string()),
  pictures: v.optional(v.record(v.string(), v.string())),
  name: v.string(),
  paused: v.boolean(),
  devices: v.array(linkedDevice),
  invites: v.array(invite),
});
export type Links = v.InferOutput<typeof links>;

const offer = v.object({ person: v.string(), device: v.string(), access });
export type Offer = v.InferOutput<typeof offer>;

/** The daemon's calls that the app passes on. See `Call` in crates/daemon/src/protocol.rs. */
type Call =
  | { method: "links" }
  | {
      method: "invite_device";
      params: { access: Access; ai: string[]; projects: string[]; past: boolean };
    }
  | { method: "withdraw_invite"; params: { id: InviteId } }
  | { method: "read_invite"; params: { link: string } }
  | { method: "accept_invite"; params: { link: string; gives: Access; ai: string[] } }
  | { method: "sign_in"; params: { device: DeviceId } }
  | { method: "unlink"; params: { device: DeviceId } }
  | { method: "share_project"; params: { devices: DeviceId[]; project: string; sees: Sees } }
  | {
      method: "share_thread";
      params: { devices: DeviceId[]; project: string; thread: string; on: boolean };
    }
  | { method: "share_ai"; params: { devices: DeviceId[]; ai: string[] } }
  | { method: "introduce"; params: { name: string } }
  | { method: "set_picture"; params: { picture: string | null } }
  | { method: "picture"; params: { hash: string } }
  | { method: "pause"; params: { paused: boolean } };

const ask = (call: Call) => invoke<unknown>("links", { call });

export const describe = (error: unknown) =>
  error instanceof Error ? error.message : typeof error === "string" ? error : "Unknown error";

type Snapshot = {
  links: Links | null;
  /** Why the links can't be read now. */
  problem: string | null;
  /** An invitation link that was opened outside the app. */
  invitation: string | null;
  /** The path of a thread, or a new one, that a link outside the app led to. */
  destination: string | null;
};

const INTERVAL = 3000;
/** Devices still have to sign in while the window is hidden, only not that soon. */
const HIDDEN_INTERVAL = 15_000;
let snapshot: Snapshot = { links: null, problem: null, invitation: null, destination: null };
let timer: ReturnType<typeof setTimeout> | undefined;
const listeners = new Set<() => void>();

function publish(next: Partial<Snapshot>) {
  const merged = { ...snapshot, ...next };
  if (JSON.stringify(merged) === JSON.stringify(snapshot)) return;
  snapshot = merged;
  for (const listener of listeners) listener();
}

/** The desktop side gives each link once, so it is kept even if the daemon does not answer. */
async function takeLink() {
  const link = v.parse(v.nullable(v.string()), await invoke<unknown>("take_link"));
  if (link === null) return;
  const destination = promptLinkAppPath(link);
  publish({
    ...(link.startsWith("hyperlattice://join/") ? { invitation: link } : {}),
    ...(destination === null ? {} : { destination }),
  });
}

async function load() {
  try {
    const [known] = await Promise.all([ask({ method: "links" }), takeLink()]);
    const next = v.parse(links, known);
    const current = new Set([next.picture, ...Object.values(next.pictures ?? {})]);
    for (const hash of pictures.keys()) if (!current.has(hash)) pictures.delete(hash);
    publish({ links: next, problem: null });
  } catch (error) {
    publish({ problem: describe(error) });
  }
}

async function poll() {
  await load();
  clearTimeout(timer);
  if (listeners.size > 0)
    timer = setTimeout(() => void poll(), document.hidden ? HIDDEN_INTERVAL : INTERVAL);
}

/** What is known may be old by then, and a link outside the app may have brought up the window. */
const shown = () => {
  if (!document.hidden) void poll();
};

function subscribe(listener: () => void) {
  listeners.add(listener);
  // Links need the app: a browser can show the interface, but can't reach the daemon.
  if (listeners.size === 1 && isTauri()) {
    document.addEventListener("visibilitychange", shown);
    void poll();
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size > 0) return;
    document.removeEventListener("visibilitychange", shown);
    clearTimeout(timer);
  };
}

export const readLinks = () => snapshot.links;
export const useLinks = () => useSyncExternalStore(subscribe, () => snapshot);

/** The local key is "you". A guest who claims your ID must never get your picture. */
export const usePictureHash = (key: string | undefined) =>
  useSyncExternalStore(subscribe, () =>
    key === "you" ? snapshot.links?.picture : key && snapshot.links?.pictures?.[key],
  );

/** Tiles, messages and menus share a single read until the picture changes. */
const pictures = new Map<string, Promise<string | null>>();
export function readPicture(hash: string) {
  const known = pictures.get(hash);
  if (known) return known;
  const pending = ask({ method: "picture", params: { hash } })
    .then((url) =>
      typeof url === "string" && /^data:image\/(?:png|jpeg|webp);base64,/.test(url) ? url : null,
    )
    .catch(() => {
      pictures.delete(hash);
      return null;
    });
  pictures.set(hash, pending);
  return pending;
}

const change = async (call: Call) => {
  const reply = await ask(call);
  await load();
  return reply;
};

export const device = {
  dismissInvitation: () => publish({ invitation: null }),
  arrive: () => publish({ destination: null }),
  /** `ai` lists the agents here that a guest may run on your usage. Empty means they only watch. */
  invite: async (gives: Access, ai: string[] = [], projects: string[] = [], past = false) =>
    v.parse(
      invite,
      await change({ method: "invite_device", params: { access: gives, ai, projects, past } }),
    ),
  withdraw: (id: InviteId) => change({ method: "withdraw_invite", params: { id } }),
  read: async (link: string) =>
    v.parse(offer, await ask({ method: "read_invite", params: { link } })),
  accept: (link: string, gives: Access, ai: string[] = []) =>
    change({ method: "accept_invite", params: { link, gives, ai } }),
  signIn: async (id: DeviceId) =>
    v.parse(v.string(), await ask({ method: "sign_in", params: { device: id } })),
  unlink: (id: DeviceId) => change({ method: "unlink", params: { device: id } }),
  shareProject: (devices: DeviceId[], project: string, sees: Sees) =>
    change({ method: "share_project", params: { devices, project, sees } }),
  shareThread: (devices: DeviceId[], project: string, thread: string, on: boolean) =>
    change({ method: "share_thread", params: { devices, project, thread, on } }),
  /** Replaces which agents here these devices may run. Takes effect at once. */
  shareAi: (devices: DeviceId[], ai: string[]) =>
    change({ method: "share_ai", params: { devices, ai } }),
  introduce: (name: string) => change({ method: "introduce", params: { name } }),
  setPicture: (picture: string | null) => change({ method: "set_picture", params: { picture } }),
  pause: (paused: boolean) => change({ method: "pause", params: { paused } }),
};

/** Runs something a button asked for, and keeps what went wrong. */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setProblem(null);
    try {
      await action();
      return true;
    } catch (error) {
      setProblem(describe(error));
      return false;
    } finally {
      setBusy(false);
    }
  };
  return { busy, problem, run };
}
