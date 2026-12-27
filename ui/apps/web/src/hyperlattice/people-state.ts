import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { EnvironmentId, ScopedThreadRef, ServerProvider } from "@t3tools/contracts";
import { useEffect, useEffectEvent, useRef, useSyncExternalStore } from "react";

import { environmentCatalog } from "../connection/catalog";
import { connectPairing } from "../connection/onboarding";
import { useQuietThreadShells } from "../state/entities";
import {
  type EnvironmentPresentation,
  useEnvironment,
  useEnvironmentProvidersIgnoringCheckedAt,
  useEnvironments,
  usePrimaryEnvironmentId,
} from "../state/environments";
import { useAtomCommand } from "../state/use-atom-command";
import { bringDraftsHome } from "./ai/bringDraftsHome";
import { describe, device, type DeviceId, type LinkedDevice, type Links, useLinks } from "./links";

/** The daemon gives linked devices addresses here. See `FIRST_PORT` in crates/daemon/src/links.rs. */
const FIRST_PORT = 47430;
const PORTS = 100;
const RETRY = 30_000;

export type Device = {
  key: string;
  name: string;
  /** The computer you are at. */
  here: boolean;
  online: boolean;
  /** Its threads and projects, once this device has signed in there. */
  environment: EnvironmentId | null;
  /** `null` for this device, and for those that were added under Settings → Connections. */
  link: LinkedDevice | null;
  /** The agents you may run there. Empty means that you only watch, `null` that it is not known. */
  agents: readonly ServerProvider[] | null;
  problem: string | null;
  /** Threads that are working right now. */
  working: (ScopedThreadRef & { title: string })[];
};

export type Person = {
  key: string;
  /** What others call them. */
  name: string;
  you: boolean;
  devices: Device[];
};

/** What is turned on there. Whether it is signed in changes, so that is not asked here. */
const isOffered = ({ enabled, installed }: ServerProvider) => enabled && installed;

function originOf(environment: EnvironmentPresentation) {
  return environment.displayUrl !== null && URL.canParse(environment.displayUrl)
    ? new URL(environment.displayUrl)
    : null;
}

const linkedOrigin = (origin: URL | null) => {
  const port = Number(origin?.port);
  return origin?.hostname === "localhost" && port >= FIRST_PORT && port < FIRST_PORT + PORTS;
};

export const isLinked = (environment: EnvironmentPresentation) => linkedOrigin(originOf(environment));

export const servedBy = (link: LinkedDevice) => (environment: EnvironmentPresentation) =>
  originOf(environment)?.origin === link.origin;

type World = {
  links: Links;
  environments: readonly EnvironmentPresentation[];
  providers: ReadonlyMap<EnvironmentId, readonly ServerProvider[]>;
  /** The environment of this computer. */
  primary: EnvironmentId | null;
  threads: readonly EnvironmentThreadShell[];
  problems: ReadonlyMap<DeviceId, string>;
};

/** Everyone, with you first and then whoever is online. */
export function peopleIn(world: World): Person[] {
  const { links, environments, providers, primary, threads, problems } = world;
  const working = new Map<EnvironmentId, Device["working"]>();
  for (const thread of threads) {
    if (!isThreadWorking(thread)) continue;
    const { environmentId, id, title } = thread;
    const list = working.get(environmentId) ?? [];
    list.push({ environmentId, threadId: id, title });
    working.set(environmentId, list);
  }
  const deviceFor = (
    environment: EnvironmentPresentation | undefined,
    rest: Pick<Device, "key" | "name" | "link">,
  ): Device => ({
    ...rest,
    here: environment !== undefined && environment.environmentId === primary,
    online: rest.link
      ? rest.link.online &&
        (rest.link.gets === "none" || environment?.connection.phase === "connected")
      : environment?.connection.phase === "connected",
    environment: environment?.environmentId ?? null,
    agents: (environment && providers.get(environment.environmentId)?.filter(isOffered)) ?? null,
    problem: (rest.link && problems.get(rest.link.id)) ?? environment?.connection.error ?? null,
    working: (environment && working.get(environment.environmentId)) ?? [],
  });

  const you: Person = { key: "you", name: links.person.name, you: true, devices: [] };
  const people = new Map<string, Person>([[you.key, you]]);
  const byOrigin = new Map<string, EnvironmentPresentation>();
  for (const environment of environments) {
    const origin = originOf(environment);
    if (origin && !byOrigin.has(origin.origin)) byOrigin.set(origin.origin, environment);
    if (linkedOrigin(origin)) continue;
    const here = environment.environmentId === primary;
    const entry = deviceFor(environment, {
      key: environment.environmentId,
      name: environment.label,
      link: null,
    });
    if (here) you.devices.unshift(entry);
    else you.devices.push(entry);
  }
  for (const link of links.devices) {
    // Anyone can claim to be you. Only a device that you gave everything is yours.
    const yours = link.gives === "owner" && link.person.id === links.person.id;
    const key = yours ? you.key : link.person.id;
    const person = people.get(key) ?? { key, name: link.person.name, you: false, devices: [] };
    const environment = byOrigin.get(link.origin);
    person.devices.push(
      deviceFor(environment, { key: link.id, name: environment?.label ?? link.name, link }),
    );
    people.set(key, person);
  }
  const rank = (person: Person) =>
    person.you ? 0 : person.devices.some(({ online }) => online) ? 1 : 2;
  return [...people.values()].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

const NO_THREADS: World["threads"] = [];

function useWorld(threads: World["threads"]): Person[] {
  const { links } = useLinks();
  const { environments } = useEnvironments();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const primary = usePrimaryEnvironmentId();
  const problems = useSyncExternalStore(subscribeToProblems, () => signInProblems);
  return links ? peopleIn({ links, environments, providers, primary, threads, problems }) : [];
}

export const usePeople = (): Person[] => useWorld(useQuietThreadShells());

/**
 * Who has the device that serves this environment, you included. `null` outside the app and
 * before the links are known. Its devices don't count working threads.
 */
export function usePersonOf(environmentId: EnvironmentId): Person | null {
  return (
    useWorld(NO_THREADS).find(({ devices }) =>
      devices.some(({ environment }) => environment === environmentId),
    ) ?? null
  );
}

/** Whose device this is, if you are a guest there. */
export function useHost(environmentId: EnvironmentId): string | null {
  const { links } = useLinks();
  const environment = useEnvironment(environmentId);
  const link = environment && links?.devices.find((entry) => servedBy(entry)(environment));
  return link?.gets === "guest" ? link.person.name : null;
}

/** Why devices could not be added to the saved environments. */
let signInProblems: ReadonlyMap<DeviceId, string> = new Map();
const problemListeners = new Set<() => void>();
const subscribeToProblems = (listener: () => void) => {
  problemListeners.add(listener);
  return () => void problemListeners.delete(listener);
};
function report(id: DeviceId, problem: string | null) {
  if ((signInProblems.get(id) ?? null) === problem) return;
  const next = new Map(signInProblems);
  if (problem === null) next.delete(id);
  else next.set(id, problem);
  signInProblems = next;
  for (const listener of problemListeners) listener();
}

/**
 * Keeps linked devices among the saved environments, where the rest of the interface finds them.
 * Mount it once.
 */
export function useSignIns(): void {
  const { links } = useLinks();
  const { environments, isReady } = useEnvironments();
  const connect = useAtomCommand(connectPairing, { reportFailure: false });
  const remove = useAtomCommand(environmentCatalog.remove, { reportFailure: false });
  const attempts = useRef(new Map<DeviceId, number>());

  const signIn = async (link: LinkedDevice) => {
    let problem: string | null = null;
    try {
      const result = await connect({ pairingUrl: await device.signIn(link.id) });
      if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
        problem = describe(squashAtomCommandFailure(result));
      }
    } catch (error) {
      problem = describe(error);
    }
    report(link.id, problem);
  };

  const sync = useEffectEvent(() => {
    if (!links || !isReady) return;
    // Keep the first match on each side, including offline and revoked devices.
    const byOrigin = new Map<string, EnvironmentPresentation>();
    const linked: { environmentId: EnvironmentId; origin: string }[] = [];
    for (const environment of environments) {
      const url = originOf(environment);
      if (!url) continue;
      const origin = url.origin;
      if (!byOrigin.has(origin)) byOrigin.set(origin, environment);
      if (linkedOrigin(url)) linked.push({ environmentId: environment.environmentId, origin });
    }
    const devices = new Map<string, LinkedDevice>();
    for (const link of links.devices) {
      if (!devices.has(link.origin)) devices.set(link.origin, link);
      if (link.gets === "none" || !link.online) continue;
      const phase = byOrigin.get(link.origin)?.connection.phase;
      // "error" means that the device refused this one, for example after its rights changed.
      if (phase !== undefined && phase !== "error") continue;
      if (Date.now() - (attempts.current.get(link.id) ?? 0) < RETRY) continue;
      attempts.current.set(link.id, Date.now());
      void signIn(link);
    }
    for (const { environmentId, origin } of linked) {
      const link = devices.get(origin);
      if (!link || link.gets === "none") {
        bringDraftsHome(environmentId);
        void remove(environmentId);
      }
    }
  });
  useEffect(() => {
    sync();
    const repeat = setInterval(sync, 5000);
    return () => clearInterval(repeat);
  }, [links, isReady]);
}
