import { scopedThreadKey } from "@t3tools/client-runtime/environment";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { CheckIcon, CopyIcon, PaperclipIcon } from "lucide-react";
import {
  memo,
  type RefObject,
  use,
  useCallback,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import { resolveAssetUrl } from "~/assets/assetUrls";
import { HiddenThreadContext } from "~/components/chat/backgroundThread";
import { openExpandedImagePreview } from "~/components/chat/ExpandedImageDialog";
import {
  buildAttachmentVideoPreview,
  buildExpandedImagePreview,
} from "~/components/chat/ExpandedImagePreview";
import { useRightPanelStore } from "~/rightPanelStore";
import { assetEnvironment } from "~/state/assets";
import { readPreparedConnection } from "~/state/session";
import { useAtomQueryRunner } from "~/state/use-atom-query-runner";
import { type ChatMessage, isFileAttachment, isImageAttachment } from "~/types";
import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import { Popover, PopoverPopup, PopoverTrigger } from "../../../components/ui/popover";
import { Textarea } from "../../../components/ui/textarea";
import { useCopyToClipboard } from "../../../hooks/useCopyToClipboard";
import { showFirst } from "../../catchup/jump";
import { threadKey as storageKey } from "../persist";
import {
  mergeResources,
  type Resource,
  resourceKey,
  resourcesWithSources,
} from "./extractResources";
import { ResourceRow } from "./ResourceRow";
import {
  attachPreview,
  attachToThread,
  type DetachedResource,
  detachFromThread,
  editExtras,
  extrasOf,
  MAX_PER_THREAD,
  previewAttachments,
  subscribeExtras,
} from "./resources";

const filters = { all: "All", url: "Links", file: "Files", attached: "Attached" };

const PAGE_SIZE = 50;
const PREVIEW_LIMIT = 10;

export type ResourcesButtonProps = {
  readonly root: RefObject<HTMLElement | null>;
  readonly threadRef: ScopedThreadRef;
  readonly messages: readonly ChatMessage[];
  readonly onOpenUrl?: (url: string) => void;
  readonly onOpenFile?: (path: string) => void;
};

/** Header control: one list of links and files from the thread, plus extras you attach. */
export const ResourcesButton = memo(function ResourcesButton({
  root,
  threadRef,
  messages,
  onOpenUrl,
  onOpenFile,
}: ResourcesButtonProps) {
  const threadKey = storageKey(threadRef.environmentId, threadRef.threadId);
  const createAssetUrl = useAtomQueryRunner(assetEnvironment.createUrl, {
    reportFailure: false,
    refresh: true,
  });
  const hidden = use(HiddenThreadContext);
  const previewRequest = useRef<AbortController | null>(null);
  const [limit, setLimit] = useState(PAGE_SIZE);
  const focusIndex = useRef<number | null>(null);
  const extras = useSyncExternalStore(
    useCallback((notify: () => void) => subscribeExtras(threadKey, notify), [threadKey]),
    () => extrasOf(threadKey),
    () => extrasOf(threadKey),
  );
  const [expanded, setExpanded] = useState(false);
  useLayoutEffect(() => {
    if (hidden) setExpanded(false);
    return () => previewRequest.current?.abort();
  }, [hidden, threadKey]);
  const [sourceUnavailable, setSourceUnavailable] = useState(false);
  const activeMessages = expanded && !hidden ? messages : null;
  const { extracted, sources } = useMemo(
    () => resourcesWithSources(activeMessages ?? []),
    [activeMessages],
  );
  const jump = async (key: string) => {
    previewRequest.current?.abort();
    const message = sources.get(key);
    const column = root.current;
    if (column && message) {
      const place = [message.id, ...(message.runId ? [`turn-fold:${message.runId}`] : [])];
      if (await showFirst(column, [place], null, new AbortController().signal)) {
        setExpanded(false);
        return;
      }
    }
    setSourceUnavailable(true);
  };
  const items = useMemo(() => mergeResources(extracted, extras), [extracted, extras]);
  const attached = useMemo(() => new Set(extras.map(resourceKey)), [extras]);
  const full = extras.length >= MAX_PER_THREAD;
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("all");
  const visible = useMemo(() => {
    const term = query.trim().toLowerCase();
    const candidates = filter === "attached" ? extras : items;
    return candidates.filter((item) => {
      const matchesKind = filter === "all" || filter === "attached" || filter === item.kind;
      return matchesKind && (!term || item.value.toLowerCase().includes(term));
    });
  }, [items, extras, filter, query]);
  const [copied, setCopied] = useState<string | number | null>(null);
  const [copyFailed, setCopyFailed] = useState(false);
  const { copyToClipboard, isCopied } = useCopyToClipboard<string | number>({
    onCopy: (value) => {
      setCopied(value);
      setCopyFailed(false);
    },
    onError: () => {
      setCopied(null);
      setCopyFailed(true);
    },
  });
  const [draft, setDraft] = useState("");
  const draftRevision = useRef(0);
  const [receipt, setReceipt] = useState("");
  const multiline = draft.includes("\n");
  const { additions, duplicates, invalid, rejected, links } = useMemo(
    () => previewAttachments(draft, extras),
    [draft, extras],
  );
  const remaining = MAX_PER_THREAD - extras.length;
  const overCapacity = additions.length > remaining;
  const [problem, setProblem] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [removed, setRemoved] = useState<DetachedResource[]>([]);
  const [editError, setEditError] = useState<string | null>(null);

  const openUpload = async (resource: Resource, button: HTMLButtonElement) => {
    previewRequest.current?.abort();
    const { attachment } = resource;
    if (!attachment) return;
    const { environmentId } = threadRef;
    if (isImageAttachment(attachment)) {
      let previewUrl = attachment.previewUrl;
      const connection = readPreparedConnection(environmentId);
      if (connection && !/^(blob|data):/.test(previewUrl ?? "")) {
        const controller = new AbortController();
        previewRequest.current = controller;
        const result = await createAssetUrl(
          {
            environmentId,
            input: { resource: { _tag: "attachment", attachmentId: attachment.id } },
          },
          { signal: controller.signal },
        ).catch(() => null);
        if (controller.signal.aborted || !button.isConnected) return;
        if (result?._tag === "Success") {
          previewUrl = resolveAssetUrl(connection.httpBaseUrl, result.value.relativeUrl) ?? previewUrl;
        }
      }
      const preview = previewUrl
        ? buildExpandedImagePreview([{ ...attachment, previewUrl }], attachment.id)
        : null;
      if (!preview) return jump(resourceKey(resource));
      openExpandedImagePreview(scopedThreadKey(threadRef), preview, true);
    } else if (isFileAttachment(attachment)) {
      const video = buildAttachmentVideoPreview(environmentId, attachment);
      if (video) openExpandedImagePreview(scopedThreadKey(threadRef), video, true);
      else if (attachment.downloadable !== false) {
        useRightPanelStore.getState().openAttachment(threadRef, attachment);
      } else return jump(resourceKey(resource));
    } else return jump(resourceKey(resource));
    setExpanded(false);
  };

  const open = (resource: Resource) => {
    previewRequest.current?.abort();
    if (resource.kind === "url") {
      if (onOpenUrl) onOpenUrl(resource.value);
      else window.open(resource.value, "_blank", "noopener,noreferrer");
      return;
    }
    onOpenFile?.(resource.value);
  };

  const attach = async () => {
    if (full || saving || overCapacity) return;
    if (!additions.length) {
      setProblem(duplicates ? "Already attached." : "Paste a URL or a file path.");
      return;
    }
    const revision = draftRevision.current;
    setReceipt("");
    setSaving(true);
    const result = await attachPreview(threadKey, additions);
    setSaving(false);
    const edited = revision !== draftRevision.current;
    if (!result || typeof result === "string") {
      setProblem(
        edited
          ? "Could not save the previous submission."
          : result === "full"
            ? "Not enough space. Shorten the list or detach resources."
            : "Could not save. Select Attach to retry.",
      );
      return;
    }
    const added = new Set(additions.map((item) => item.value));
    setRemoved((previous) => previous.filter((item) => !added.has(item.value)));
    if (!edited) setDraft(rejected.join("\n"));
    if (multiline || edited || !result.saved) {
      const skipped = duplicates + additions.length - result.saved;
      setReceipt(
        `Saved ${result.saved} new ${result.saved === 1 ? "resource" : "resources"}.` +
          (skipped ? ` Skipped ${skipped} duplicate${skipped === 1 ? "" : "s"}.` : "") +
          (edited
            ? " Your edits are unchanged."
            : invalid.length
              ? ` Kept ${invalid.length} invalid ${invalid.length === 1 ? "line" : "lines"} for correction.`
              : ""),
      );
    }
    setProblem(null);
    if (edited) return;
    setLimit(PAGE_SIZE);
    setQuery((current) => (current === query ? "" : current));
    if (filter !== "attached" && additions.some((item) => item.kind !== filter)) setFilter("all");
  };

  const saveResource = async (resource: Resource) => {
    if (saving || full || resource.attachment) return;
    setSaving(true);
    setReceipt("");
    const result = await attachPreview(threadKey, [resource]);
    setSaving(false);
    if (!result || typeof result === "string") {
      setEditError(
        result === "full"
          ? "Attached is full. Detach a resource to make room."
          : "Could not save. Select Save to Attached to retry.",
      );
      return;
    }
    setEditError(null);
    setRemoved((previous) => previous.filter((item) => item.value !== resource.value));
    setReceipt(result.saved ? "Saved to Attached." : "Already attached.");
  };

  const detach = async (value: string) => {
    setSaving(true);
    setReceipt("");
    const result = await editExtras(() => detachFromThread(threadKey, value));
    setSaving(false);
    setEditError(result === null ? "Could not detach. Select Detach to retry." : null);
    if (result && result !== "absent") {
      setRemoved((previous) =>
        [result, ...previous.filter((item) => item.value !== value)].slice(0, MAX_PER_THREAD),
      );
    }
  };

  const undo = async ({ value, index }: DetachedResource) => {
    setSaving(true);
    const restored = await editExtras(() => attachToThread(threadKey, value, index));
    setSaving(false);
    setEditError(restored ? null : "Could not restore. Select Undo to retry.");
    if (restored) setRemoved((previous) => previous.filter((item) => item.value !== value));
  };

  return (
    <Popover
      open={expanded && !hidden}
      onOpenChange={(open) => {
        previewRequest.current?.abort();
        setLimit(PAGE_SIZE);
        setSourceUnavailable(false);
        setExpanded(open);
      }}
    >
      <PopoverTrigger
        render={
          <Button
            type="button"
            size="icon-sm"
            variant="ghost-muted"
            aria-label="Conversation resources"
          />
        }
      >
        <PaperclipIcon />
      </PopoverTrigger>
      <PopoverPopup width="sm" align="end" padding="compact" className="w-72">
        <div className="flex flex-col gap-1" data-conversation-resources>
          <div className="flex items-center justify-between px-2 pt-1">
            <p className="text-xs font-medium text-muted-foreground">Resources</p>
            {items.length > 0 ? (
              <Button
                type="button"
                size="xs"
                variant="ghost-muted"
                disabled={visible.length === 0}
                title="Copy filtered resources, one per line"
                onClick={() =>
                  copyToClipboard(visible.map((item) => item.value).join("\n"), visible.length)
                }
              >
                {isCopied && typeof copied === "number" ? <CheckIcon /> : <CopyIcon />}
                Copy list ({visible.length})
              </Button>
            ) : null}
          </div>
          {items.length > 0 || query || filter !== "all" ? (
            <div className="flex items-center gap-1 px-2">
              <Input
                type="search"
                size="compact"
                className="min-w-0"
                aria-label="Search resources"
                placeholder="Search resources"
                value={query}
                onChange={(event) => {
                  setLimit(PAGE_SIZE);
                  setQuery(event.currentTarget.value);
                }}
              />
              <select
                aria-label="Filter resources"
                className="h-7 rounded-md border border-border bg-background px-1 text-xs"
                value={filter}
                onChange={(event) => {
                  setLimit(PAGE_SIZE);
                  setFilter(event.currentTarget.value);
                }}
              >
                {Object.entries(filters).map(([value, label]) => (
                  <option key={value} value={value}>
                    {label}
                  </option>
                ))}
              </select>
            </div>
          ) : null}
          {visible.length === 0 ? (
            <p className="px-2 py-2 text-sm text-muted-foreground">
              {items.length === 0
                ? "Links and files from this thread show up here."
                : "No matching resources."}
            </p>
          ) : (
            <ul
              className="flex max-h-64 flex-col overflow-y-auto"
              ref={(list) => {
                if (!list || focusIndex.current === null) return;
                list.children.item(focusIndex.current)?.querySelector("button")?.focus();
                focusIndex.current = null;
              }}
            >
              {visible.slice(0, limit).map((resource) => {
                const key = resourceKey(resource);
                const isAttached = attached.has(key);
                return (
                  <ResourceRow
                    key={key}
                    resource={resource}
                    attached={isAttached}
                    saving={saving}
                    full={full}
                    copied={isCopied && copied === key}
                    onOpen={(button) =>
                      resource.attachment ? void openUpload(resource, button) : open(resource)
                    }
                    onJump={sources.has(key) ? () => void jump(key) : null}
                    onCopy={() => void copyToClipboard(resource.value, key)}
                    onToggle={() =>
                      isAttached ? void detach(resource.value) : void saveResource(resource)
                    }
                  />
                );
              })}
              {visible.length > limit ? (
                <li>
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost-muted"
                    onClick={() => {
                      focusIndex.current = limit;
                      setLimit(limit + PAGE_SIZE);
                    }}
                  >
                    Show {Math.min(PAGE_SIZE, visible.length - limit)} more ({visible.length - limit}{" "}
                    remaining)
                  </Button>
                </li>
              ) : null}
            </ul>
          )}
          {sourceUnavailable ? (
            <p role="status" className="px-2 text-xs text-muted-foreground">
              The source message is hidden or unavailable.
            </p>
          ) : null}
          <div role="status" className={copyFailed ? "px-2 text-xs" : "sr-only"}>
            {copyFailed ? "Could not copy to clipboard." : null}
            {isCopied && typeof copied === "string" ? "Resource copied." : null}
            {isCopied && typeof copied === "number"
              ? `Copied ${copied} ${copied === 1 ? "resource" : "resources"}.`
              : null}
          </div>
          {removed.length > 0 ? (
            <div role="status" className="max-h-20 overflow-y-auto px-2 text-xs">
              {removed.map((item) =>
                extras.some((extra) => extra.value === item.value) ? null : (
                  <div key={item.value} className="flex items-center gap-1">
                    <span className="min-w-0 flex-1 truncate" title={item.value}>
                      Detached {item.value}
                    </span>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      aria-label={`Undo detach of ${item.value}`}
                      disabled={saving || full}
                      onClick={() => void undo(item)}
                    >
                      Undo
                    </Button>
                  </div>
                ),
              )}
            </div>
          ) : null}
          {editError ? (
            <p role="alert" className="px-2 text-xs">
              {editError}
            </p>
          ) : null}
          <form
            className="flex items-center gap-1.5 border-t border-border/70 px-2 pt-2 pb-1"
            onSubmit={(event) => {
              event.preventDefault();
              void attach();
            }}
          >
            <Textarea
              size="sm"
              rows={multiline ? 3 : 1}
              className="min-w-0 [&_textarea]:resize-none [&_textarea]:[field-sizing:fixed]"
              value={draft}
              aria-label="URL or path to attach"
              placeholder="URL or path, one per line"
              onKeyDown={(event) => {
                if (
                  event.key === "Enter" &&
                  !event.shiftKey &&
                  !event.nativeEvent.isComposing &&
                  !multiline
                ) {
                  event.preventDefault();
                  void attach();
                }
              }}
              onChange={(event) => {
                draftRevision.current++;
                setReceipt("");
                setDraft(event.currentTarget.value);
                if (problem) setProblem(null);
              }}
            />
            <Button
              type="submit"
              size="xs"
              variant="outline"
              disabled={full || saving || overCapacity || (multiline && !additions.length)}
            >
              {multiline
                ? `Attach ${additions.length} new${invalid.length || duplicates ? " only" : ""}`
                : "Attach"}
            </Button>
          </form>
          {receipt ? (
            <p role="status" className="px-2 pb-1 text-xs">
              {receipt}
            </p>
          ) : null}
          {multiline ? (
            <div className="space-y-1 px-2 text-xs">
              <div role="status">
                <p>New links {links} · New files {additions.length - links}</p>
                <p>Duplicates {duplicates} · Invalid {invalid.length}</p>
                {invalid.length ? (
                  <p className="max-h-10 overflow-y-auto text-destructive-foreground">
                    Invalid lines {invalid.slice(0, PREVIEW_LIMIT).join(", ")}
                    {invalid.length > PREVIEW_LIMIT
                      ? ` and ${invalid.length - PREVIEW_LIMIT} more`
                      : ""}{" "}
                    will stay in the field. Quote filenames with spaces.
                  </p>
                ) : null}
                {overCapacity ? (
                  <p className="text-destructive-foreground">
                    Only {remaining} slots left. Remove {additions.length - remaining} to attach.
                  </p>
                ) : null}
              </div>
              <ul aria-label="Resources to attach" className="max-h-28 overflow-y-auto">
                {additions.slice(0, PREVIEW_LIMIT).map((item) => (
                  <li key={resourceKey(item)} className="wrap-anywhere">
                    <span className="text-muted-foreground">
                      {item.kind === "url" ? "Link" : "File"}
                    </span>{" "}
                    {item.value}
                  </li>
                ))}
              </ul>
              {additions.length > PREVIEW_LIMIT ? (
                <p>Showing the first {PREVIEW_LIMIT} of {additions.length} new resources.</p>
              ) : null}
            </div>
          ) : null}
          <p role="status" className="px-2 pb-1 text-xs text-muted-foreground">
            {extras.length}/{MAX_PER_THREAD} in Attached.
            {full ? " Detach one to add another." : null}
            {extras.length > 0 ? " Detaching leaves original messages unchanged." : null}
          </p>
          {problem ? (
            <p role="alert" className="px-2 pb-1 text-xs text-destructive-foreground">
              {problem}
            </p>
          ) : null}
        </div>
      </PopoverPopup>
    </Popover>
  );
});
