import { scopedThreadKey } from "@t3tools/client-runtime/environment";
import { isAtomCommandInterrupted, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { use, useLayoutEffect } from "react";

import { BackgroundThreadContext } from "~/components/chat/backgroundThread";
import { openPreviewSession } from "~/components/preview/openPreviewSession";
import { useRightPanelStore } from "~/rightPanelStore";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { previewEnvironment } from "~/state/preview";

import { isPinned, isReopenPaused, listPinned, subscribeToPins } from "./pinnedTabs";
import { previewUrlIsOpen, restorePinnedTabs } from "./restorePinnedTabs";

export async function openPinnedPreview(
  threadRef: ScopedThreadRef,
  url: string,
  signal?: AbortSignal,
): Promise<void> {
  const key = scopedThreadKey(threadRef);
  const removed = new AbortController();
  const active = signal ? AbortSignal.any([signal, removed.signal]) : removed.signal;
  const unsubscribe = subscribeToPins(() => {
    if (!isPinned(key, url)) removed.abort();
  });
  try {
    const result = await openPreviewSession({
      openPreview: async (input) => {
        // Settings hydration can race a manual open or thread change.
        active.throwIfAborted();
        if (!isPinned(key, url) || previewUrlIsOpen(threadRef, url)) {
          throw new DOMException("Pin no longer needs opening", "AbortError");
        }
        const response = await runAtomCommand(appAtomRegistry, previewEnvironment.open, input, {
          signal: active,
        });
        // openPreviewSession applies successful snapshots as the active tab.
        active.throwIfAborted();
        if (!isPinned(key, url) || isAtomCommandInterrupted(response)) {
          throw new DOMException("Open interrupted", "AbortError");
        }
        return response;
      },
      threadRef,
      url,
    });
    active.throwIfAborted();
    if (!isPinned(key, url)) throw new DOMException("Tab unpinned", "AbortError");
    if (result._tag === "Failure") throw result.cause;
    useRightPanelStore.getState().openBrowser(threadRef, result.value.tabId);
  } finally {
    unsubscribe();
  }
}

/** Restore pins when the thread becomes active, independently of metadata edits. */
export function PinnedTabHost(props: { readonly threadRef: ScopedThreadRef | null }): null {
  const background = use(BackgroundThreadContext);
  const environmentId = props.threadRef?.environmentId ?? null;
  const threadId = props.threadRef?.threadId ?? null;

  useLayoutEffect(() => {
    if (background || environmentId === null || threadId === null) return;
    const threadRef = { environmentId, threadId };
    const key = scopedThreadKey(threadRef);
    const controller = new AbortController();
    const { signal } = controller;
    queueMicrotask(() => {
      if (signal.aborted || isReopenPaused(key)) return;
      if (!listPinned(key).length) return;
      const unsubscribe = subscribeToPins(() => {
        // Unpinning cancels only that URL. Pausing stops the whole restore.
        if (isReopenPaused(key)) controller.abort();
      });
      signal.addEventListener("abort", unsubscribe, { once: true });
      void restorePinnedTabs((ref, url) => openPinnedPreview(ref, url, signal), {
        threadRef,
        signal,
      }).finally(() => {
        signal.removeEventListener("abort", unsubscribe);
        unsubscribe();
      });
    });
    return () => controller.abort();
  }, [background, environmentId, threadId]);

  return null;
}
