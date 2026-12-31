/** Estimate how far a long job is from the thread shell, without opening it. */
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { resolveThreadWorkingStartedAt } from "@t3tools/client-runtime/state/models";
import {
  hasUnseenCompletion,
  resolveThreadListStatus,
  type ThreadListStatus,
} from "@t3tools/client-runtime/state/thread-status";

import { threadKey } from "../persist";

export const PROGRESS_KEY = "hyperlattice:progress:v1";

/** Typical long-job length used when nothing more specific is known. */
export const HEURISTIC_MS = 8 * 60_000;

export type StoredProgress = {
  readonly percent?: number;
  readonly done?: number;
  readonly total?: number;
  readonly detail?: string;
  readonly lastPercent?: number;
  readonly lastMeasured?: boolean;
  readonly peakTasks?: number;
  readonly runId?: string;
};

export type ProgressPhase = "done" | "working" | "needs-input" | "failed" | "idle";

export type ProgressSource = "complete" | "explicit" | "plan" | "tasks" | "elapsed" | "last" | "none";

export type ProgressEstimate = {
  readonly percent: number | null;
  readonly phase: ProgressPhase;
  readonly indeterminate: boolean;
  readonly needsInput: boolean;
  readonly visible: boolean;
  readonly timeLeftMs: number | null;
  readonly elapsedMs: number | null;
  readonly detail: string;
  readonly hover: string;
  readonly source: ProgressSource;
};

export type ProgressThread = Pick<
  EnvironmentThreadShell,
  | "environmentId"
  | "id"
  | "title"
  | "latestRun"
  | "runtime"
  | "hasPendingApprovals"
  | "hasPendingUserInput"
  | "pendingBackgroundTasks"
> & {
  readonly pendingSubagentRequest?: EnvironmentThreadShell["pendingSubagentRequest"];
  readonly pendingGuestMessageCount?: EnvironmentThreadShell["pendingGuestMessageCount"];
  readonly blockedOnThreadWait?: EnvironmentThreadShell["blockedOnThreadWait"];
  readonly connectionPhase?: EnvironmentThreadShell["connectionPhase"];
  readonly remoteWorking?: EnvironmentThreadShell["remoteWorking"];
  readonly settledOverride?: EnvironmentThreadShell["settledOverride"];
  readonly lastVisitedAt?: EnvironmentThreadShell["lastVisitedAt"];
  readonly source?: Pick<
    EnvironmentThreadShell["source"],
    "pendingRuntimeRequest" | "latestRunQuiet"
  >;
};

export type DeriveProgressOptions = {
  readonly hideTimeEstimates?: boolean;
  readonly now?: number;
  readonly text?: string | null;
  readonly stored?: StoredProgress | null;
};

const NEEDS_INPUT: ReadonlySet<ThreadListStatus> = new Set([
  "input",
  "approval",
  "action",
  "request",
]);
const WORKING: ReadonlySet<ThreadListStatus> = new Set(["working", "preparing", "waiting"]);
const FAILED_RUN = new Set(["failed", "interrupted", "cancelled", "rolled_back"]);

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

const finitePercent = (value: unknown): number | null => {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return clamp(Math.round(value), 0, 100);
};

const finiteCount = (value: unknown): number | null => {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return null;
  return Math.floor(value);
};

type Entry = StoredProgress & { readonly explicit?: true };
type Entries = Record<string, Entry>;

function parseStored(value: unknown): Entries | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const out: Entries = {};
  for (const [key, entry] of Object.entries(value as Record<string, unknown>)) {
    if (typeof key !== "string" || key === "") continue;
    const parsed = parseEntry(entry);
    if (parsed) {
      out[key] = (entry as Entry).explicit === true ? { ...parsed, explicit: true } : parsed;
    }
  }
  return out;
}

function parseEntry(value: unknown): StoredProgress | null {
  if (typeof value === "number") {
    const percent = finitePercent(value);
    return percent === null ? null : { percent };
  }
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const raw = value as Record<string, unknown>;
  const percent = finitePercent(raw.percent);
  const done = finiteCount(raw.done);
  const total = finiteCount(raw.total);
  const lastPercent = finitePercent(raw.lastPercent);
  const peakTasks = finiteCount(raw.peakTasks);
  const detail = typeof raw.detail === "string" && raw.detail.trim() !== "" ? raw.detail.trim() : undefined;
  if (
    percent === null &&
    done === null &&
    total === null &&
    lastPercent === null &&
    peakTasks === null &&
    detail === undefined
  ) {
    return null;
  }
  return {
    ...(percent === null ? {} : { percent }),
    ...(done === null ? {} : { done }),
    ...(total === null || total === 0 ? {} : { total }),
    ...(lastPercent === null ? {} : { lastPercent }),
    ...(lastPercent !== null && raw.lastMeasured === true ? { lastMeasured: true } : {}),
    ...(typeof raw.runId === "string" ? { runId: raw.runId } : {}),
    ...(peakTasks === null || peakTasks === 0 ? {} : { peakTasks }),
    ...(detail === undefined ? {} : { detail }),
  };
}

const MAX_ESTIMATES = 256;
let cachedRaw: string | null = null;
let cachedEntries: Entries = {};
const pending = new Map<string, Entry>();
let flushingSoon = false;

function readAll(): Entries | null {
  try {
    const raw = localStorage.getItem(PROGRESS_KEY);
    if (raw !== cachedRaw) {
      let next: Entries = {};
      try {
        if (raw) next = parseStored(JSON.parse(raw)) ?? {};
      } catch {
        // Replace malformed JSON on the next write.
      }
      // Respect clears and concurrent edits to the same thread in another window.
      for (const key of pending.keys()) {
        if (!raw || JSON.stringify(next[key]) !== JSON.stringify(cachedEntries[key])) {
          pending.delete(key);
        }
      }
      cachedEntries = next;
      cachedRaw = raw;
    }
    return cachedEntries;
  } catch {
    pending.clear();
    return null;
  }
}

function isEstimateOnly(entry: Entry): boolean {
  return (
    !entry.explicit &&
    entry.percent == null &&
    entry.done == null &&
    entry.total == null &&
    entry.detail == null
  );
}

function flush(entries: Entries, clearKey?: string): void {
  const all = { ...entries };
  if (clearKey !== undefined) delete all[clearKey];
  for (const [key, entry] of pending) {
    // Move changed estimates to the end so we evict the oldest changes first.
    delete all[key];
    all[key] = entry;
  }
  pending.clear();
  const estimates = Object.keys(all).filter((key) => isEstimateOnly(all[key]!));
  for (const key of estimates.slice(0, -MAX_ESTIMATES)) delete all[key];
  try {
    const raw = JSON.stringify(all);
    localStorage.setItem(PROGRESS_KEY, raw);
    cachedRaw = raw;
    cachedEntries = all;
  } catch {
    // Keep the last successful snapshot if storage is blocked or full.
  }
}

function keyOf(thread: Pick<ProgressThread, "environmentId" | "id">): string | null {
  if (thread.environmentId == null || thread.id == null) return null;
  return threadKey(String(thread.environmentId), String(thread.id));
}

/** Optional explicit progress an agent or the UI stored for this thread. */
export function readProgress(key: string): StoredProgress | null {
  const entries = readAll();
  const entry = pending.get(key) ?? entries?.[key];
  if (!entry?.explicit) return entry ?? null;
  const { explicit, ...stored } = entry;
  return stored;
}

/** Store or clear explicit progress. A number is a 0-100 percent. */
export function setProgress(key: string, value: number | StoredProgress | null): void {
  const entries = readAll();
  if (!entries) return;
  const previous = pending.get(key) ?? entries[key] ?? null;
  const parsed = parseEntry(value);
  if (parsed === null) {
    pending.delete(key);
    flush(entries, key);
    return;
  }
  const entry = {
    ...(parsed.runId ? forRun(parsed.runId, previous) : previous),
    ...parsed,
    ...(parsed.percent === undefined ? {} : { lastPercent: parsed.percent }),
  };
  // Explicit lastPercent/peakTasks alone would otherwise look like automatic history.
  pending.set(key, isEstimateOnly(entry) ? { ...entry, explicit: true } : entry);
  flush(entries);
}

function forRun(runId: string | undefined, entry: Entry | null): Entry | null {
  if (!entry?.runId || entry.runId === runId) return entry;
  // Task counts and estimates belong to a single run. Keep explicit thread preferences.
  const {
    lastPercent, lastMeasured, peakTasks, runId: previousRun, explicit: marker, ...explicit
  } = entry;
  return explicit;
}

/** Only persist committed estimates that changed since the previous render. */
export function rememberProgress(thread: ProgressThread, estimate: ProgressEstimate): void {
  if (estimate.phase !== "working" || estimate.percent == null) return;
  const key = keyOf(thread);
  if (!key) return;
  const all = readAll();
  if (!all) return;
  const runId = thread.latestRun?.runId;
  const previous = forRun(runId, pending.get(key) ?? all[key] ?? null);
  const peakTasks = Math.max(previous?.peakTasks ?? 0, thread.pendingBackgroundTasks?.length ?? 0);
  const lastMeasured = estimate.source === "tasks" || estimate.source === "plan";
  if (
    previous?.lastPercent === estimate.percent &&
    Boolean(previous.lastMeasured) === lastMeasured &&
    (previous.peakTasks ?? 0) === peakTasks
  ) {
    return;
  }
  const { lastMeasured: previousMeasured, ...rest } = previous ?? {};
  pending.set(key, {
    ...rest,
    lastPercent: estimate.percent,
    ...(lastMeasured ? { lastMeasured } : {}),
    ...(runId ? { runId } : {}),
    ...(peakTasks ? { peakTasks } : {}),
  });
  // Persist a single update immediately and batch the rest of this effect pass.
  if (flushingSoon) return;
  flush(all);
  flushingSoon = true;
  queueMicrotask(() => {
    flushingSoon = false;
    if (!pending.size) return;
    const entries = readAll();
    if (entries && pending.size) flush(entries);
  });
}

/** Checklist ticks, "step 3 of 8", or "3/8 steps" in thread text. */
export function parsePlanSteps(text: string): { done: number; total: number } | null {
  const checks = [...text.matchAll(/^\s*(?:[-*+]|\d+[.)])\s+\[([ xX])\]/gm)];
  if (checks.length >= 2) {
    const done = checks.filter((match) => match[1] !== " ").length;
    return { done, total: checks.length };
  }
  const named =
    text.match(/\bstep\s+(\d+)\s*(?:of|\/)\s*(\d+)\b/i) ??
    text.match(/\b(\d+)\s*(?:of|\/)\s*(\d+)\s+steps?\b/i);
  if (named) {
    const done = Number(named[1]);
    const total = Number(named[2]);
    if (total > 0 && done >= 0 && done <= total) return { done, total };
  }
  return null;
}

function planOf(
  stored: StoredProgress | null,
  text: string | null | undefined,
): { done: number; total: number } | null {
  if (stored?.total != null && stored.total > 0) {
    const done = clamp(stored.done ?? 0, 0, stored.total);
    return { done, total: stored.total };
  }
  if (text) return parsePlanSteps(text);
  return null;
}

function fromPlan(plan: { done: number; total: number }): number {
  if (plan.total <= 0) return 5;
  return clamp(Math.round((plan.done / plan.total) * 100), 0, 99);
}

function fromTasks(pending: number, peak: number): number {
  const total = Math.max(peak, pending, 1);
  const done = Math.max(0, total - pending);
  return clamp(Math.round((done / total) * 100) || 5, 5, 95);
}

function fromElapsed(elapsedMs: number): number {
  if (elapsedMs <= 0) return 5;
  const ratio = 1 - Math.exp(-elapsedMs / HEURISTIC_MS);
  return clamp(Math.round(5 + ratio * 90), 5, 95);
}

function elapsedOf(thread: ProgressThread, now: number): number | null {
  const started = resolveThreadWorkingStartedAt({
    latestRun: thread.latestRun,
    runtime: thread.runtime,
  });
  const stamp = started ?? thread.latestRun?.startedAt ?? thread.latestRun?.requestedAt ?? null;
  if (stamp == null) return null;
  const startedMs = Date.parse(stamp);
  if (Number.isNaN(startedMs)) return null;
  return Math.max(0, now - startedMs);
}

function timeLeftOf(elapsedMs: number | null, percent: number | null): number | null {
  if (elapsedMs == null || percent == null) return null;
  if (percent < 5 || percent > 95 || elapsedMs <= 0) return null;
  return Math.round((elapsedMs * (100 - percent)) / percent);
}

export function formatTimeLeft(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  if (seconds < 60) return `${seconds}s left`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m left`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest === 0 ? `${hours}h left` : `${hours}h ${rest}m left`;
}

function runCompleted(thread: ProgressThread): boolean {
  const run = thread.latestRun;
  if (run == null) return false;
  if (FAILED_RUN.has(run.status)) return false;
  if (run.status === "completed") return true;
  return run.completedAt != null && run.status !== "running";
}

function isSettled(thread: ProgressThread): boolean {
  return thread.settledOverride === "settled";
}

function isUnseen(thread: ProgressThread): boolean {
  if (hasUnseenCompletion(thread)) return true;
  if (!runCompleted(thread)) return false;
  if (thread.source?.latestRunQuiet === true) return false;
  if (thread.lastVisitedAt == null) return true;
  const completedAt = thread.latestRun?.completedAt;
  if (completedAt == null) return false;
  const completedMs = Date.parse(completedAt);
  const visitedMs = Date.parse(thread.lastVisitedAt);
  if (Number.isNaN(completedMs)) return false;
  if (Number.isNaN(visitedMs)) return true;
  return completedMs > visitedMs;
}

function statusOf(thread: ProgressThread): ThreadListStatus {
  return resolveThreadListStatus({
    hasPendingApprovals: thread.hasPendingApprovals,
    hasPendingUserInput: thread.hasPendingUserInput,
    pendingSubagentRequest: thread.pendingSubagentRequest ?? null,
    pendingGuestMessageCount: thread.pendingGuestMessageCount ?? 0,
    runtime: thread.runtime,
    blockedOnThreadWait: thread.blockedOnThreadWait === true,
    connectionPhase: thread.connectionPhase ?? "connected",
    remoteWorking: thread.remoteWorking === true,
    ...(thread.pendingBackgroundTasks
      ? { pendingBackgroundTasks: thread.pendingBackgroundTasks }
      : {}),
    ...(thread.source ? { source: thread.source } : {}),
  });
}

// Resolve visibility before reading storage or mounting clock effects for sidebar rows.
export function progressPhase(thread: ProgressThread): ProgressPhase {
  const status = statusOf(thread);
  if (NEEDS_INPUT.has(status) || thread.hasPendingUserInput || thread.hasPendingApprovals) {
    return "needs-input";
  }
  if (WORKING.has(status) || thread.remoteWorking || thread.pendingBackgroundTasks?.length) {
    return "working";
  }
  if (isSettled(thread) || (runCompleted(thread) && isUnseen(thread))) return "done";
  if (status === "failed" || thread.latestRun?.status === "failed") return "failed";
  return "idle";
}

type ProgressValue = Omit<ProgressEstimate, "hover">;

export function isEstimated({ source }: ProgressValue): boolean {
  return source !== "explicit" && source !== "complete" && source !== "none";
}

export function progressStatus(progress: ProgressValue): string {
  const { phase, percent } = progress;
  if (phase === "done") return "Done";
  if (phase === "idle") return "Idle";
  const status = phase === "needs-input" ? "Needs input" : phase === "failed" ? "Failed" : "Working";
  if (percent == null) return status;
  const value = isEstimated(progress) ? `Estimated ${percent}%` : `${percent}%`;
  return phase === "working" ? value : `${status} · ${value}`;
}

export function progressTooltip(title: string, estimate: ProgressValue, preview?: string): string {
  const status = progressStatus(estimate);
  const lines = [`${title} · ${status}`];
  const detail = preview?.trim() || estimate.detail;
  if (detail && detail !== status && !status.startsWith(`${detail} · `)) lines.push(detail);
  if (estimate.timeLeftMs != null) {
    lines.push(`Estimated time · ${formatTimeLeft(estimate.timeLeftMs)}`);
  }
  return lines.join("\n");
}

function finish(thread: ProgressThread, partial: ProgressValue): ProgressEstimate {
  return { ...partial, hover: progressTooltip(thread.title, partial) };
}

/**
 * 0-100 progress from the shell. Completed unseen or settled work is 100.
 * Working jobs use an explicit percent, a plan, pending tasks, then elapsed time.
 * Needs-input keeps the last estimate, or stays indeterminate.
 */
export function deriveProgress(
  thread: ProgressThread,
  nowOrOptions: number | DeriveProgressOptions = Date.now(),
  maybeOptions?: DeriveProgressOptions,
): ProgressEstimate {
  const options: DeriveProgressOptions =
    typeof nowOrOptions === "number" ? { now: nowOrOptions, ...maybeOptions } : nowOrOptions;
  return derivePhaseProgress(thread, progressPhase(thread), options);
}

export function derivePhaseProgress(
  thread: ProgressThread,
  phase: ProgressPhase,
  options: DeriveProgressOptions = {},
): ProgressEstimate {
  const now = options.now ?? Date.now();
  const key = keyOf(thread);
  const stored = forRun(
    thread.latestRun?.runId,
    options.stored !== undefined ? options.stored : key ? readProgress(key) : null,
  );
  const elapsedMs = options.hideTimeEstimates ? null : elapsedOf(thread, now);
  const pending = thread.pendingBackgroundTasks?.length ?? 0;
  // Older history can include elapsed guesses without any indication of their source.
  const last =
    stored?.percent ??
    (options.hideTimeEstimates && !stored?.lastMeasured ? null : stored?.lastPercent ?? null);

  if (phase === "needs-input") {
    const indeterminate = last == null;
    return finish(thread, {
      percent: last,
      phase: "needs-input",
      indeterminate,
      needsInput: true,
      visible: true,
      timeLeftMs: timeLeftOf(elapsedMs, last),
      elapsedMs,
      detail: stored?.detail ?? "Needs input",
      source: last == null ? "none" : stored?.percent != null ? "explicit" : "last",
    });
  }

  if (phase === "working") {
    let percent: number;
    let source: ProgressSource;
    let detail: string;
    const explicit = stored?.percent;
    const plan = planOf(stored, options.text);
    if (explicit != null) {
      percent = clamp(explicit, 0, 99);
      source = "explicit";
      detail = stored?.detail ?? `${percent}%`;
    } else if (plan) {
      percent = fromPlan(plan);
      source = "plan";
      detail = stored?.detail ?? `Step ${plan.done} of ${plan.total}`;
    } else if (pending > 0) {
      const peak = Math.max(stored?.peakTasks ?? 0, pending);
      percent = fromTasks(pending, peak);
      source = "tasks";
      detail =
        stored?.detail ??
        (pending === 1 ? "1 background task" : `${pending} background tasks`);
    } else if (options.hideTimeEstimates) {
      return finish(thread, {
        percent: null,
        phase,
        indeterminate: true,
        needsInput: false,
        visible: false,
        timeLeftMs: null,
        elapsedMs,
        detail: stored?.detail ?? "Working",
        source: "none",
      });
    } else {
      percent = fromElapsed(elapsedMs ?? 0);
      source = "elapsed";
      detail = stored?.detail ?? "Working";
    }
    return finish(thread, {
      percent,
      phase: "working",
      indeterminate: false,
      needsInput: false,
      visible: true,
      timeLeftMs: timeLeftOf(elapsedMs, percent),
      elapsedMs,
      detail,
      source,
    });
  }

  if (phase === "done") {
    return finish(thread, {
      percent: 100,
      phase: "done",
      indeterminate: false,
      needsInput: false,
      visible: true,
      timeLeftMs: null,
      elapsedMs,
      detail: stored?.detail ?? "Done",
      source: "complete",
    });
  }

  if (phase === "failed") {
    return finish(thread, {
      percent: last,
      phase: "failed",
      indeterminate: last == null,
      needsInput: false,
      visible: last != null || options.hideTimeEstimates === true,
      timeLeftMs: null,
      elapsedMs,
      detail: stored?.detail ?? "Failed",
      source: last == null ? "none" : stored?.percent != null ? "explicit" : "last",
    });
  }

  return finish(thread, {
    percent: runCompleted(thread) ? 100 : null,
    phase: runCompleted(thread) ? "done" : "idle",
    indeterminate: false,
    needsInput: false,
    visible: false,
    timeLeftMs: null,
    elapsedMs,
    detail: stored?.detail ?? (runCompleted(thread) ? "Done" : "Idle"),
    source: runCompleted(thread) ? "complete" : "none",
  });
}
