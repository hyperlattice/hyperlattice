import {
  BookmarkPlusIcon,
  CheckIcon,
  CopyIcon,
  FileIcon,
  LinkIcon,
  MessageSquareIcon,
  PaperclipIcon,
  XIcon,
} from "lucide-react";

import { type ChatAttachment, isFileAttachment, isImageAttachment, isVideoAttachment } from "~/types";
import { Button } from "../../../components/ui/button";
import { classifyResource, type Resource, resourceKey, resourceLabel } from "./extractResources";

const rowClass =
  "flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

function AttachmentButton({
  attachment,
  onOpen,
}: {
  attachment: ChatAttachment;
  onOpen: (button: HTMLButtonElement) => void;
}) {
  const canOpen =
    isImageAttachment(attachment) ||
    (isFileAttachment(attachment) &&
      (attachment.downloadable !== false || (attachment.previewUrl && isVideoAttachment(attachment))));
  return (
    <button
      type="button"
      title={`${canOpen ? "Open upload" : "Jump to source"}: ${attachment.name}`}
      onClick={(event) => onOpen(event.currentTarget)}
      className={rowClass}
    >
      <PaperclipIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
      <span className="min-w-0 truncate">{attachment.name}</span>
      <span className="shrink-0 text-xs text-muted-foreground">
        {canOpen ? "Upload" : "Upload (source)"}
      </span>
    </button>
  );
}

type ResourceRowProps = {
  resource: Resource;
  attached: boolean;
  saving: boolean;
  full: boolean;
  copied: boolean;
  onOpen: (button: HTMLButtonElement) => void;
  onJump: (() => void) | null;
  onCopy: () => void;
  onToggle: () => void;
};

export function ResourceRow({
  resource,
  attached,
  saving,
  full,
  copied,
  onOpen,
  onJump,
  onCopy,
  onToggle,
}: ResourceRowProps) {
  const { attachment, kind, value } = resource;
  const Icon = kind === "url" ? LinkIcon : FileIcon;
  // Decoded file URLs must still identify the same path after a storage reload.
  const candidate = onJump && !attachment && !attached ? classifyResource(value) : null;
  const canSave = candidate && resourceKey(candidate) === resourceKey(resource);
  return (
    <li className="flex items-center">
      {attachment ? (
        <AttachmentButton attachment={attachment} onOpen={onOpen} />
      ) : (
        <button
          type="button"
          title={value}
          onClick={(event) => onOpen(event.currentTarget)}
          className={rowClass}
        >
          <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="min-w-0 truncate">{resourceLabel(resource)}</span>
        </button>
      )}
      {onJump ? (
        <Button
          type="button"
          size="icon-xs"
          variant="ghost-muted"
          title="Jump to source"
          aria-label={`Jump to source of ${value}`}
          onClick={onJump}
        >
          <MessageSquareIcon />
        </Button>
      ) : null}
      <Button
        type="button"
        size="icon-xs"
        variant="ghost-muted"
        title={attachment ? "Copy upload name" : kind === "url" ? "Copy link" : "Copy path"}
        aria-label={`Copy ${value}`}
        onClick={onCopy}
      >
        {copied ? <CheckIcon /> : <CopyIcon />}
      </Button>
      {attached || canSave ? (
        <Button
          type="button"
          size="icon-xs"
          variant="ghost-muted"
          title={attached ? "Remove from Attached only" : "Save to Attached"}
          aria-label={attached ? `Detach ${value} from Attached` : `Save ${value} to Attached`}
          disabled={saving || (!attached && full)}
          onClick={onToggle}
        >
          {attached ? <XIcon /> : <BookmarkPlusIcon />}
        </Button>
      ) : null}
    </li>
  );
}
