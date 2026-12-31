import {
  parseScopedThreadKey,
  scopedThreadKey,
} from "@t3tools/client-runtime/environment";
import {
  EnvironmentId,
  ThreadId,
  type ScopedThreadRef,
} from "@t3tools/contracts";

import { readThreadPreviewState } from "~/previewStateStore";

import {
  allPinned,
  isPinned,
  isReopenPaused,
  listPinned,
  pinnedUrlKey,
  pinnedUrlsMatch,
  resetPinFailuresForTests,
  setPinFailed,
  type PinnedTab,
} from "./pinnedTabs";

export type OpenPinnedPreview = (
  threadRef: ScopedThreadRef,
  url: string,
) => void | Promise<unknown>;

export interface RestorePinnedTabsOptions {
  /** Restore only this thread. Omit to restore every pinned tab. */
  readonly threadRef?: ScopedThreadRef;
  readonly threadKey?: string;
  readonly signal?: AbortSignal;
  /** Defaults to open preview sessions for that thread. */
  readonly isOpen?: (threadKey: string, url: string, threadRef: ScopedThreadRef) => boolean;
}

export interface RestorePinnedTabsResult {
  readonly restored: readonly PinnedTab[];
  readonly skipped: readonly PinnedTab[];
  readonly failed: readonly PinnedTab[];
}

const inFlight = new Set<string>();

export async function openPinOnce(
  threadRef: ScopedThreadRef,
  url: string,
  openPreview: OpenPinnedPreview,
  options?: RestorePinnedTabsOptions & { readonly automatic?: boolean },
): Promise<boolean> {
  const threadKey = options?.threadKey ?? scopedThreadKey(threadRef);
  const key = `${scopedThreadKey(threadRef)}\0${pinnedUrlKey(url)}`;
  // Manual opens remain available when automatic reopening is paused.
  const cancelled = () =>
    options?.signal?.aborted ||
    (options?.automatic && isReopenPaused(threadKey)) ||
    !isPinned(threadKey, url);
  const isOpen = () =>
    options?.isOpen?.(threadKey, url, threadRef) ?? previewUrlIsOpen(threadRef, url);
  if (cancelled()) return false;
  if (inFlight.has(key)) return false;
  if (isOpen()) {
    setPinFailed(threadKey, url, false);
    return false;
  }
  inFlight.add(key);
  try {
    await openPreview(threadRef, url);
    if (cancelled()) return false;
    setPinFailed(threadKey, url, false);
    return true;
  } catch (error) {
    if (cancelled()) return false;
    if (isOpen()) {
      setPinFailed(threadKey, url, false);
      return false;
    }
    if (error instanceof Error && error.name === "AbortError") return false;
    setPinFailed(threadKey, url, true);
    throw error;
  } finally {
    inFlight.delete(key);
  }
}

export function threadRefFromPinnedTab(tab: PinnedTab): ScopedThreadRef | null {
  if (tab.environmentId && tab.threadId) {
    return {
      environmentId: EnvironmentId.make(tab.environmentId),
      threadId: ThreadId.make(tab.threadId),
    };
  }
  const scoped = parseScopedThreadKey(tab.threadKey);
  if (scoped) return scoped;
  const slash = tab.threadKey.indexOf("/");
  if (slash > 0 && slash < tab.threadKey.length - 1) {
    return {
      environmentId: EnvironmentId.make(tab.threadKey.slice(0, slash)),
      threadId: ThreadId.make(tab.threadKey.slice(slash + 1)),
    };
  }
  return null;
}

function sessionUrl(navStatus: { _tag: string; url?: string }): string | null {
  if (navStatus._tag === "Idle" || typeof navStatus.url !== "string") return null;
  return navStatus.url;
}

export function findPinnedPreview(threadRef: ScopedThreadRef, url: string) {
  const state = readThreadPreviewState(threadRef);
  return Object.values(state.sessions).find((session) => {
    const openUrl = sessionUrl(session.navStatus);
    return openUrl !== null && pinnedUrlsMatch(openUrl, url);
  });
}

export function previewUrlIsOpen(threadRef: ScopedThreadRef, url: string): boolean {
  return findPinnedPreview(threadRef, url) !== undefined;
}

function pinsToRestore(options: RestorePinnedTabsOptions | undefined): PinnedTab[] {
  if (options?.threadRef) return listPinned(scopedThreadKey(options.threadRef));
  if (options?.threadKey) return listPinned(options.threadKey);
  return allPinned();
}

/**
 * Reopen pinned tabs that are not already open.
 * Idempotent: a second call skips URLs that are open or still opening.
 */
export async function restorePinnedTabs(
  openPreview: OpenPinnedPreview,
  options?: RestorePinnedTabsOptions,
): Promise<RestorePinnedTabsResult> {
  const restored: PinnedTab[] = [];
  const skipped: PinnedTab[] = [];
  const failed: PinnedTab[] = [];
  const pins = pinsToRestore(options);

  for (const tab of pins) {
    const threadRef = options?.threadRef ?? threadRefFromPinnedTab(tab);
    if (!threadRef) {
      skipped.push(tab);
      continue;
    }
    try {
      const opened = await openPinOnce(threadRef, tab.url, openPreview, {
        ...options,
        threadKey: tab.threadKey,
        automatic: true,
      });
      if (opened) {
        restored.push(tab);
      } else {
        skipped.push(tab);
      }
    } catch {
      failed.push(tab);
    }
  }

  return { restored, skipped, failed };
}

/** Test helper: drop in-flight restore keys. */
export function resetPinnedTabRestoreForTests(): void {
  inFlight.clear();
  resetPinFailuresForTests();
}
