import { CopyIcon, MessageSquareReplyIcon } from "lucide-react";
import type { ReactNode } from "react";

import ChatMarkdown from "../../components/ChatMarkdown";
import { Button } from "../../components/ui/button";
import { SharedTooltipTrigger } from "../../components/ui/shared-tooltip";
import { cn } from "../../lib/utils";
import { readLocalApi } from "../../localApi";
import { formatShortTimestamp } from "../../timestampFormat";
import { ReceivedText } from "../handoff/ReceivedText";
import { Avatar } from "../people/Avatar";
import { menuHandlers } from "../people/Tile";
import { dayOf, type Entry } from "./order";
import type { Message, MessageId } from "./talks";
import { copyMessage, useMessageDisplay } from "./useMessageDisplay";

/** `id` is theirs: a name proves nothing. */
export type Names = { you: string; them: string; id: string };

const nameOf = ({ mine }: Message, { you, them }: Names) => (mine ? you : them);

export function Messages({
  entries,
  names,
  newFrom,
  openThread,
  onOpenThread,
}: {
  entries: readonly Entry[];
  names: Names;
  /** The first one you had not read when you came. */
  newFrom: MessageId | null;
  openThread: MessageId | null;
  /** Not in a thread: threads have one level. */
  onOpenThread?: (message: MessageId) => void;
}) {
  const display = useMessageDisplay();
  return (
    <ol className="flex flex-col">
      {entries.map(({ message, replies, heads }) => (
        <Row
          key={message.id}
          display={display}
          message={message}
          replies={replies}
          names={names}
          heads={heads}
          isNew={message.id === newFrom}
          open={message.id === openThread}
          onOpenThread={onOpenThread}
        />
      ))}
    </ol>
  );
}

/** Its handlers are made in here, so a message that stayed the same does not render again. */
function Row({
  display,
  message,
  replies,
  names,
  heads,
  isNew,
  open,
  onOpenThread,
}: {
  display: ReturnType<typeof useMessageDisplay>;
  message: Message;
  replies: readonly Message[];
  names: Names;
  heads: boolean;
  isNew: boolean;
  open: boolean;
  onOpenThread: ((message: MessageId) => void) | undefined;
}) {
  return (
    <li data-message-id={message.id}>
      {isNew ? <NewLine /> : null}
      <Bubble
        display={display}
        message={message}
        names={names}
        heads={heads}
        open={open}
        {...(onOpenThread && message.reply_to === null
          ? { onReply: () => onOpenThread(message.id) }
          : {})}
      >
        {onOpenThread && replies.length > 0 ? (
          <Replies replies={replies} names={names} onClick={() => onOpenThread(message.id)} />
        ) : null}
      </Bubble>
    </li>
  );
}

const NewLine = () => (
  <div className="mx-4 mt-3 flex items-center gap-2.5 text-warning-foreground text-xs">
    <span aria-hidden className="h-px flex-1 bg-current" />
    New
  </div>
);

function Bubble({
  display,
  message,
  names,
  heads,
  open,
  onReply,
  children,
}: {
  display: ReturnType<typeof useMessageDisplay>;
  message: Message;
  names: Names;
  heads: boolean;
  open: boolean;
  onReply?: () => void;
  children: ReactNode;
}) {
  const name = nameOf(message, names);
  const time = formatShortTimestamp(message.at, display.format);
  const day = dayOf(message.at);
  const copy = () => copyMessage(message.text);
  const { onContextMenu } = menuHandlers((at, source) => {
    void readLocalApi()
      ?.contextMenu.show(
        [
          ...(onReply ? [{ id: "reply", label: "Reply in thread" }] : []),
          { id: "copy", label: "Copy message" },
        ],
        at,
        source,
        { minWidth: 160 },
      )
      .then((choice) => {
        if (choice === "reply") onReply?.();
        if (choice === "copy") copy();
      });
  });
  return (
    <article
      aria-label={`${name}, ${day}, ${time}`}
      onContextMenu={(event) => {
        // Links and selected text keep their own menu.
        const target = event.target as Element;
        if (target.closest("a, button") || !window.getSelection()?.isCollapsed) return;
        onContextMenu(event);
      }}
      className={cn(
        "group/message relative flex gap-3 px-4 py-1 hover:bg-accent/50",
        heads && "mt-3",
        open && "bg-accent/50",
      )}
    >
      <div className="w-9 shrink-0">
        {heads ? (
          <Avatar
            person={message.mine ? "you" : names.id}
            name={name}
            className="mt-0.5 size-9 rounded-[28%]"
          />
        ) : (
          <time
            dateTime={message.at}
            className="block pt-0.5 text-right text-2xs text-muted-foreground leading-5 opacity-0 group-hover/message:opacity-100"
          >
            {time.replace(/\s?[AP]M$/i, "")}
          </time>
        )}
      </div>
      <div className="min-w-0 flex-1">
        {heads ? (
          <p className="flex items-baseline gap-2">
            <span className="truncate font-semibold text-sm">{name}</span>
            <time dateTime={message.at} className="shrink-0 text-muted-foreground text-xs">
              {day}, {time}
            </time>
          </p>
        ) : null}
        <ReceivedText
          message={message}
          from={{ id: names.id, name: names.them }}
          markdown={(text) => (
            <ChatMarkdown
              text={text}
              cwd={undefined}
              environmentId={display.environment}
              lineBreaks
              parseRawHtml={false}
              className="text-sm"
            />
          )}
        />
        {message.mine && !message.delivered ? (
          <p className="text-muted-foreground text-xs">Waiting for {names.them} to come online</p>
        ) : null}
        {children}
      </div>
      <div className="absolute -top-3 right-4 flex rounded-lg border border-border bg-popover p-0.5 opacity-0 shadow-xs/5 focus-within:opacity-100 group-hover/message:opacity-100 pointer-coarse:opacity-100">
        {onReply ? (
          <SharedTooltipTrigger
            label="Reply in thread"
            render={
              <Button
                size="icon-xs"
                variant="ghost"
                aria-label="Reply in thread"
                onClick={onReply}
              />
            }
          >
            <MessageSquareReplyIcon />
          </SharedTooltipTrigger>
        ) : null}
        <SharedTooltipTrigger
          label="Copy message"
          render={
            <Button size="icon-xs" variant="ghost" aria-label="Copy message" onClick={copy} />
          }
        >
          <CopyIcon />
        </SharedTooltipTrigger>
      </div>
    </article>
  );
}

function Replies({
  replies,
  names,
  onClick,
}: {
  replies: readonly Message[];
  names: Names;
  onClick: () => void;
}) {
  const writers = [...new Set(replies.map((reply) => reply.mine))];
  const unread = replies.filter(({ read }) => !read).length;
  return (
    <button
      type="button"
      onClick={onClick}
      className="my-1 flex cursor-pointer items-center gap-2 rounded-md py-0.5 pe-1.5 text-xs outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
    >
      <span className="flex gap-0.5">
        {writers.map((mine) => (
          <Avatar
            key={mine ? "you" : names.id}
            person={mine ? "you" : names.id}
            name={mine ? names.you : names.them}
            className="size-5 rounded-[28%]"
          />
        ))}
      </span>
      <span className="font-semibold text-warning-foreground">
        {replies.length === 1 ? "1 reply" : `${replies.length} replies`}
      </span>
      {unread > 0 ? <span className="text-muted-foreground">{unread} new</span> : null}
    </button>
  );
}
