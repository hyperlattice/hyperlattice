import { parseScopedThreadKey, scopedThreadKey } from "@t3tools/client-runtime/environment";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { useGT } from "gt-react";
import { Check, Pencil, Pin, PinOff, X } from "lucide-react";
import { memo, use, useCallback, useLayoutEffect, useRef, useState } from "react";

import { BackgroundThreadContext } from "~/components/chat/backgroundThread";
import { dockFloatingPreviewInPanel } from "~/components/preview/agentOpenedPreviews";
import { Button } from "~/components/ui/button";
import { Input } from "~/components/ui/input";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "~/components/ui/popover";
import { toastManager } from "~/components/ui/toast";
import { setActivePreviewTab, useThreadPreviewState } from "~/previewStateStore";
import { useRightPanelStore } from "~/rightPanelStore";

import { openPinnedPreview } from "./PinnedTabHost";
import {
  isPinned,
  isReopenPaused,
  listPinned,
  pinFailed,
  setPinFailed,
  setReopenPaused,
  subscribeToPinSaveErrors,
  subscribeToPins,
  trySetPinNickname,
  unpin,
} from "./pinnedTabs";
import { findPinnedPreview, openPinOnce, previewUrlIsOpen } from "./restorePinnedTabs";

function RetryPin({
  threadRef,
  url,
  disabled,
  retry,
}: {
  threadRef: ScopedThreadRef;
  url: string;
  disabled: boolean;
  retry: () => Promise<void>;
}) {
  const gt = useGT();
  const [pending, setPending] = useState(false);
  const { sessions } = useThreadPreviewState(threadRef);
  useLayoutEffect(() => {
    // Another entry point may have opened the URL since the failure.
    if (previewUrlIsOpen(threadRef, url)) setPinFailed(scopedThreadKey(threadRef), url, false);
  }, [sessions, threadRef, url]);
  return (
    <Button
      variant="ghost"
      size="xs"
      disabled={disabled || pending}
      title={gt`Unable to open pinned tab`}
      aria-label={gt`Retry opening ${{ url }}`}
      onClick={() => {
        setPending(true);
        void retry().finally(() => setPending(false));
      }}
    >
      {pending ? gt`Retrying…` : gt`Retry`}
    </Button>
  );
}

export const PinnedTabsMenu = memo(function PinnedTabsMenu({
  threadKey,
  browserAvailable,
}: {
  threadKey: string;
  browserAvailable: boolean;
}) {
  const gt = useGT();
  const background = use(BackgroundThreadContext);
  const canOpen = browserAvailable && !background;
  const lifetime = useRef<AbortSignal | null>(null);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [editing, setEditing] = useState<{ url: string; draft: string } | null>(null);
  const changeOpen = useCallback((next: boolean) => {
    setOpen(next);
    if (!next) {
      setQuery("");
      setEditing(null);
    }
  }, []);
  const [pins, setPins] = useState(() => listPinned(threadKey));
  const [paused, setPaused] = useState(() => isReopenPaused(threadKey));
  // Keep listening even with no pins so the first context-menu pin can report errors.
  useLayoutEffect(() => {
    if (background) return;
    return subscribeToPinSaveErrors((key, action) => {
      if (key !== threadKey) return;
      const titles = {
        pin: gt`Unable to pin tab`,
        unpin: gt`Unable to unpin tab`,
        pause: gt`Unable to save automatic reopening preference`,
        nickname: gt`Unable to save nickname`,
      };
      toastManager.add({ type: "error", title: titles[action] });
    });
  }, [background, gt, threadKey]);
  useLayoutEffect(() => {
    const refresh = () => {
      const next = listPinned(threadKey);
      setPins(next);
      if (!next.length) changeOpen(false);
      setEditing((current) => (next.some((pin) => pin.url === current?.url) ? current : null));
      setPaused(isReopenPaused(threadKey));
    };
    changeOpen(false);
    refresh();
    return subscribeToPins(refresh);
  }, [threadKey, changeOpen]);
  useLayoutEffect(() => {
    if (!canOpen) {
      changeOpen(false);
      return;
    }
    const controller = new AbortController();
    lifetime.current = controller.signal;
    return () => controller.abort();
  }, [threadKey, canOpen, changeOpen]);

  const threadRef = parseScopedThreadKey(threadKey);
  if (!threadRef || pins.length === 0) return null;
  const openTab = async (url: string, retry = false) => {
    const signal = lifetime.current;
    if (!canOpen || !signal || signal.aborted || !isPinned(threadKey, url)) return;
    try {
      if (retry && !pinFailed(threadKey, url)) return;
      if (!retry) {
        changeOpen(false);
        const existing = findPinnedPreview(threadRef, url);
        if (existing) {
          setPinFailed(threadKey, url, false);
          useRightPanelStore.getState().openBrowser(threadRef, existing.tabId);
          dockFloatingPreviewInPanel(threadRef);
          setActivePreviewTab(threadRef, existing.tabId);
          return;
        }
      }
      await openPinOnce(threadRef, url, (ref, target) => openPinnedPreview(ref, target, signal), {
        signal,
      });
    } catch {
      if (!signal.aborted && isPinned(threadKey, url)) {
        toastManager.add({ type: "error", title: gt`Unable to open pinned tab` });
      }
    }
  };
  const label = gt`Pinned browser tabs`;
  const search = query.trim().toLowerCase();
  const visible = search
    ? pins.filter(({ url, title, nickname }) =>
        [url, title, nickname].some((field) => field?.toLowerCase().includes(search)),
      )
    : pins;
  return (
    <Popover open={open} onOpenChange={changeOpen}>
      <PopoverTrigger
        aria-label={label}
        title={label}
        className="[-webkit-app-region:no-drag]"
        render={<Button variant="ghost-muted" size="icon-xs" />}
      >
        <Pin />
      </PopoverTrigger>
      <PopoverPopup align="end" width="md" padding="compact">
        <PopoverTitle className="mb-1 text-xs">{label}</PopoverTitle>
        <label className="mb-1 flex items-center gap-2 px-2 py-1 text-xs">
          <input
            type="checkbox"
            checked={paused}
            onChange={(event) => setReopenPaused(threadKey, event.target.checked)}
          />
          {gt`Pause automatic reopening for this thread`}
        </label>
        {(pins.length >= 5 || query !== "") && (
          <Input
            size="compact"
            type="search"
            aria-label={gt`Filter pinned tabs`}
            placeholder={gt`Filter by URL, title or nickname`}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        )}
        <div className="max-h-72 overflow-y-auto">
          {visible.length === 0 && (
            <p role="status" className="p-2 text-xs text-muted-foreground">
              {gt`No matching tabs`}
            </p>
          )}
          {visible.map(({ url, title, nickname }) =>
            editing?.url === url ? (
              <form
                key={url}
                className="py-1"
                onSubmit={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  if (trySetPinNickname(threadKey, url, editing.draft)) setEditing(null);
                }}
                onKeyDown={(event) => {
                  if (event.key !== "Escape" || event.nativeEvent.isComposing) return;
                  event.preventDefault();
                  event.stopPropagation();
                  setEditing(null);
                }}
              >
                <div className="flex items-center gap-1">
                  <Input
                    autoFocus
                    size="compact"
                    aria-label={gt`Nickname for ${{ url }}`}
                    placeholder={gt`Optional nickname`}
                    value={editing.draft}
                    onChange={(event) => setEditing({ url, draft: event.target.value })}
                  />
                  <Button
                    type="submit"
                    size="icon-xs"
                    variant="ghost"
                    aria-label={gt`Save nickname`}
                    title={gt`Save nickname`}
                  >
                    <Check />
                  </Button>
                  <Button
                    type="button"
                    size="icon-xs"
                    variant="ghost-muted"
                    aria-label={gt`Cancel`}
                    title={gt`Cancel`}
                    onClick={() => setEditing(null)}
                  >
                    <X />
                  </Button>
                </div>
                <div className="truncate px-2 text-xs text-muted-foreground" dir="ltr" title={url}>
                  {url}
                </div>
              </form>
            ) : (
              <div key={url} className="flex items-center gap-1">
                <Button
                  variant="ghost"
                  size="sm-multiline"
                  className="min-w-0 flex-1 justify-start text-left"
                  title={url}
                  disabled={!canOpen}
                  onClick={() => void openTab(url)}
                >
                  <span className="min-w-0 text-xs">
                    {(nickname || title) && (
                      <span className="block truncate" dir="auto">
                        {nickname || title}
                      </span>
                    )}
                    <span className="block truncate text-muted-foreground" dir="ltr">
                      {url}
                    </span>
                  </span>
                </Button>
                {pinFailed(threadKey, url) && (
                  <RetryPin
                    threadRef={threadRef}
                    url={url}
                    disabled={!canOpen}
                    retry={() => openTab(url, true)}
                  />
                )}
                <Button
                  variant="ghost-muted"
                  size="icon-xs"
                  aria-label={gt`Edit nickname for ${{ url }}`}
                  title={gt`Edit nickname`}
                  onClick={() => setEditing({ url, draft: nickname ?? "" })}
                >
                  <Pencil />
                </Button>
                <Button
                  variant="ghost-muted"
                  size="icon-xs"
                  aria-label={gt`Unpin ${{ url }}`}
                  title={gt`Unpin`}
                  onClick={() => unpin(threadKey, url)}
                >
                  <PinOff />
                </Button>
              </div>
            ),
          )}
        </div>
      </PopoverPopup>
    </Popover>
  );
});
