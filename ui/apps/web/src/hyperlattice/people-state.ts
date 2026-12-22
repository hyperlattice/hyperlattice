import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import type { EnvironmentId } from "@t3tools/contracts";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import { environmentCatalog } from "../connection/catalog";
import { connectPairing } from "../connection/onboarding";
import { useQuietThreadShells } from "../state/entities";
import {
  type EnvironmentPresentation,
  useEnvironment,
  useEnvironments,
  usePrimaryEnvironmentId,
} from "../state/environments";
import { useAtomCommand } from "../state/use-atom-command";
import { describe, device, type DeviceId, type LinkedDevice, useLinks } from "./links";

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
  problem: string | null;
  /** Threads that are working right now. */
  working: number;
};

export type Person = {
  key: string;
  /** What others call them. */
  name: string;
  you: boolean;
  devices: Device[];
};

function originOf(environment: EnvironmentPresentation) {
  return environment.displayUrl !== null && URL.canParse(environment.displayUrl)
    ? new URL(environment.displayUrl)
    : null;
}

const isLinked = (environment: EnvironmentPresentation) => {
  const origin = originOf(environment);
  const port = Number(origin?.port);
  return origin?.hostname === "localhost" && port >= FIRST_PORT && port < FIRST_PORT + PORTS;
};

const servedBy = (link: LinkedDevice) => (environment: EnvironmentPresentation) =>
  originOf(environment)?.origin === link.origin;

/** Everyone, with you first and then whoever is online. */
export function usePeople(): Person[] {
  const { links } = useLinks();
  const { environments } = useEnvironments();
  const primary = usePrimaryEnvironmentId();
  const threads = useQuietThreadShells();
  const problems = useSignIns();
  if (!links) return [];

  const deviceFor = (
    environment: EnvironmentPresentation | undefined,
    rest: Pick<Device, "key" | "name" | "link">,
  ): Device => ({
    ...rest,
    here: environment !== undefined && environment.environmentId === primary,
    online: rest.link
      ? rest.link.online && (rest.link.gets === "none" || environment?.connection.phase === "connected")
      : environment?.connection.phase === "connected",
    environment: environment?.environmentId ?? null,
    problem: (rest.link && problems.get(rest.link.id)) ?? environment?.connection.error ?? null,
    working: threads.filter(
      (thread) => thread.environmentId === environment?.environmentId && isThreadWorking(thread),
    ).length,
  });

  const you: Person = { key: "you", name: links.person.name, you: true, devices: [] };
  const people = new Map<string, Person>([[you.key, you]]);
  for (const environment of environments) {
    if (isLinked(environment)) continue;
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
    const environment = environments.find(servedBy(link));
    person.devices.push(
      deviceFor(environment, { key: link.id, name: environment?.label ?? link.name, link }),
    );
    people.set(key, person);
  }
  const rank = (person: Person) =>
    person.you ? 0 : person.devices.some(({ online }) => online) ? 1 : 2;
  return [...people.values()].sort(
    (a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name),
  );
}

/** Whose device this is, if you are a guest there. */
export function useHost(environmentId: EnvironmentId): string | null {
  const { links } = useLinks();
  const environment = useEnvironment(environmentId);
  const link = environment && links?.devices.find((entry) => servedBy(entry)(environment));
  return link?.gets === "guest" ? link.person.name : null;
}

/**
 * Keeps linked devices among the saved environments, where the rest of the interface finds them.
 * Returns why a device could not be added.
 */
function useSignIns(): ReadonlyMap<DeviceId, string> {
  const { links } = useLinks();
  const { environments, isReady } = useEnvironments();
  const connect = useAtomCommand(connectPairing, { reportFailure: false });
  const remove = useAtomCommand(environmentCatalog.remove, { reportFailure: false });
  const attempts = useRef(new Map<DeviceId, number>());
  const [problems, setProblems] = useState<ReadonlyMap<DeviceId, string>>(new Map());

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
    setProblems((before) => {
      const next = new Map(before);
      if (problem === null) next.delete(link.id);
      else next.set(link.id, problem);
      return next;
    });
  };

  const sync = useEffectEvent(() => {
    if (!links || !isReady) return;
    for (const link of links.devices) {
      if (link.gets === "none" || !link.online) continue;
      const phase = environments.find(servedBy(link))?.connection.phase;
      // "error" means that the device refused this one, for example after its rights changed.
      if (phase !== undefined && phase !== "error") continue;
      if (Date.now() - (attempts.current.get(link.id) ?? 0) < RETRY) continue;
      attempts.current.set(link.id, Date.now());
      void signIn(link);
    }
    for (const environment of environments) {
      const link = links.devices.find((entry) => servedBy(entry)(environment));
      if (isLinked(environment) && (!link || link.gets === "none")) {
        void remove(environment.environmentId);
      }
    }
  });
  useEffect(() => {
    sync();
    const repeat = setInterval(sync, 5000);
    return () => clearInterval(repeat);
  }, [links, isReady]);
  return problems;
}
