import { type EnvironmentThreadShell, threadRuntimeIsActive } from "@t3tools/client-runtime/state/shell";
import { ACTIVITY_REPEAT_MS, type ActivityReport, type EnvironmentId } from "@t3tools/contracts";
import { useEffect, useEffectEvent, useState, useSyncExternalStore } from "react";

import { readThreadShells, useProjects, useQuietThreadShells } from "../../state/entities";
import {
  useEnvironmentProvidersIgnoringCheckedAt,
  usePrimaryEnvironmentId,
} from "../../state/environments";
import { useThreadPopoutStore } from "../../threadPopoutStore";
import { activityRequest } from "../access";
import { useLinks } from "../links";
import { usePeople } from "../people-state";
import { sameJson } from "../sameJson";
import { makeChangeReader } from "./changes";
import { type Changes, type OthersThread, othersThreads, reportOf } from "./others";

/** How often the files of working threads are read again. */
export const REFRESH_MS = 30_000;

type Others = { threads: readonly OthersThread[]; changes: ReadonlyMap<string, Changes> };
const NOBODY: Others = { threads: [], changes: new Map() };
let others = NOBODY;
const listeners = new Set<() => void>();

export const sameChanges = (a: Others["changes"], b: Others["changes"]) =>
  a.size === b.size && [...b].every(([key, changes]) => sameJson(changes, a.get(key)));

export function publishOthers(next: Others) {
  // Most reads find nothing new. Then the chats and the Team page have nothing to draw.
  if (sameJson(others.threads, next.threads) && sameChanges(others.changes, next.changes)) return;
  others = next;
  for (const listener of listeners) listener();
}
export const useOthers = () =>
  useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => others,
  );

const worksOn = (server: EnvironmentId | null) => (thread: EnvironmentThreadShell) =>
  thread.environmentId === server && threadRuntimeIsActive(thread.runtime);

/** Whether anyone can ask which files changed: you at a window, or an agent at work here. */
const isAsked = (server: EnvironmentId | null) =>
  !document.hidden ||
  useThreadPopoutStore.getState().popouts.length > 0 ||
  readThreadShells().some(worksOn(server));

/**
 * Tells your own server what linked people are doing, so that your agents can ask. Mount it once
 * for the whole app. It does nothing while nobody shares anything with you.
 */
export function ActivityRelay() {
  const { links } = useLinks();
  const watching = links && !links.paused && links.devices.some(({ gets }) => gets !== "none");
  return watching ? <Relay /> : null;
}

function Relay() {
  const people = usePeople();
  const projects = useProjects();
  const threads = useQuietThreadShells();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const primary = usePrimaryEnvironmentId();
  const [relay] = useState(() => ({
    refresh: makeChangeReader(),
    /** The report the server has, and when it got it. */
    sent: "",
    at: 0,
    busy: false,
    again: false,
    stopped: false,
  }));
  const seen = othersThreads({ people, projects, threads, providers, primary, now: Date.now() });
  const signature = JSON.stringify(
    seen.map(({ key, title, state, run, branch, folder }) => [key, title, state, run, branch, folder]),
  );
  const working = threads.some(worksOn(primary));

  const send = useEffectEvent(async (report: ActivityReport) => {
    const text = JSON.stringify(report);
    const empty = report.threads.length === 0;
    if (primary === null || (empty && relay.sent === "")) return;
    if (relay.sent === text && (empty || Date.now() - relay.at < ACTIVITY_REPEAT_MS)) return;
    const response = await activityRequest(primary, report);
    if (!response.ok) return;
    relay.sent = text;
    relay.at = Date.now();
  });
  const update = useEffectEvent(async () => {
    if (relay.busy) {
      relay.again = true;
      return;
    }
    relay.busy = true;
    try {
      const now = Date.now();
      const current = othersThreads({ people, projects, threads, providers, primary, now });
      // Reports go on while nobody asks, because the server drops old ones. The files can wait:
      // each read is work for the device of someone else.
      const changes = await relay.refresh(current, now, isAsked(primary));
      if (relay.stopped) return;
      publishOthers(current.length === 0 ? NOBODY : { threads: current, changes });
      await send(reportOf(current, changes));
    } catch {
      // The next one tries again. Until then the server drops what it has once it is old.
    } finally {
      relay.busy = false;
    }
    if (relay.again && !relay.stopped) {
      relay.again = false;
      void update();
    }
  });
  const stop = useEffectEvent(() => {
    publishOthers(NOBODY);
    void send({ threads: [] }).catch(() => {});
  });

  useEffect(() => {
    void update();
  }, [signature, primary, working]);
  useEffect(() => {
    relay.stopped = false;
    const timer = setInterval(() => void update(), REFRESH_MS);
    const shown = () => {
      if (!document.hidden) void update();
    };
    document.addEventListener("visibilitychange", shown);
    return () => {
      relay.stopped = true;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", shown);
      stop();
    };
  }, [relay]);
  return null;
}
