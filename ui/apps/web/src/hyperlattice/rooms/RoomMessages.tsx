import { type Room, type RoomBot, type RoomMessage, ROOM_MAX_RELAYS } from "@t3tools/contracts";
import { CopyIcon } from "lucide-react";
import type { ReactNode } from "react";

import ChatMarkdown from "../../components/ChatMarkdown";
import { Button } from "../../components/ui/button";
import { SharedTooltipTrigger } from "../../components/ui/shared-tooltip";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { usePrimarySettings } from "../../hooks/useSettings";
import { cn } from "../../lib/utils";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { formatShortTimestamp } from "../../timestampFormat";
import { Initial } from "../Initial";
import { useAction } from "../links";
import { TextButton } from "../people/parts";
import { sayList } from "../people/sharing";
import { dayOf } from "../talk/order";
import { heads, waitingFor } from "./messages";
import { theRoom } from "./rooms";

type Context = {
  room: Room;
  /** Also those that left the chat. */
  bots: readonly RoomBot[];
};

export function RoomMessages({
  messages,
  you,
  ...context
}: { messages: readonly RoomMessage[]; you: string } & Context) {
  return (
    <ol className="flex flex-col">
      {messages.map((message, index) => (
        <li key={message.id}>
          <Bubble
            message={message}
            name={message.from === null ? you : message.name}
            headed={heads(messages[index - 1], message)}
          >
            <Calls message={message} later={messages.slice(index + 1)} {...context} />
          </Bubble>
        </li>
      ))}
    </ol>
  );
}

/** Looks like a message between people, in talk/Messages.tsx. */
function Bubble({
  message,
  name,
  headed,
  children,
}: {
  message: RoomMessage;
  name: string;
  headed: boolean;
  children: ReactNode;
}) {
  const environment = usePrimaryEnvironmentId();
  const format = usePrimarySettings((settings) => settings.timestampFormat);
  const { copyToClipboard } = useCopyToClipboard();
  const at = new Date(message.at).toISOString();
  const time = formatShortTimestamp(at, format);
  return (
    <article
      aria-label={`${name}, ${dayOf(at)}, ${time}`}
      className={cn(
        "group/message relative flex gap-3 px-4 py-1 hover:bg-accent/50",
        headed && "mt-3",
      )}
    >
      <div className="w-9 shrink-0">
        {headed ? (
          <Initial name={name} className="mt-0.5 size-9 rounded-[28%]" />
        ) : (
          <time
            dateTime={at}
            className="block pt-0.5 text-right text-2xs text-muted-foreground leading-5 opacity-0 group-hover/message:opacity-100"
          >
            {time.replace(/\s?[AP]M$/i, "")}
          </time>
        )}
      </div>
      <div className="min-w-0 flex-1">
        {headed ? (
          <p className="flex items-baseline gap-2">
            <span className="truncate font-semibold text-sm">{name}</span>
            <time dateTime={at} className="shrink-0 text-muted-foreground text-xs">
              {dayOf(at)}, {time}
            </time>
          </p>
        ) : null}
        <ChatMarkdown
          text={message.text}
          cwd={undefined}
          environmentId={environment ?? undefined}
          lineBreaks
          parseRawHtml={false}
          className="text-sm"
        />
        {children}
      </div>
      <div className="absolute -top-3 right-4 flex rounded-lg border border-border bg-popover p-0.5 opacity-0 shadow-xs/5 focus-within:opacity-100 group-hover/message:opacity-100 pointer-coarse:opacity-100">
        <SharedTooltipTrigger
          label="Copy message"
          render={
            <Button
              size="icon-xs"
              variant="ghost"
              aria-label="Copy message"
              onClick={() => copyToClipboard(message.text)}
            />
          }
        >
          <CopyIcon />
        </SharedTooltipTrigger>
      </div>
    </article>
  );
}

/** What became of a message to bots. */
function Calls({
  message,
  later,
  room,
  bots,
}: { message: RoomMessage; later: readonly RoomMessage[] } & Context) {
  const { busy, problem, run } = useAction();
  const nameOf = (id: string) => bots.find((bot) => bot.id === id)?.name ?? "Bot";
  const calling = message.calls.filter(({ state }) => state === "calling");
  const failed = message.calls.filter(({ state }) => state === "failed");
  const waiting = waitingFor(message, later, room.bots);
  return (
    <div className="text-muted-foreground text-xs empty:hidden">
      {calling.length > 0 ? (
        <p role="status">Calling {sayList(calling.map(({ bot }) => nameOf(bot)))}…</p>
      ) : null}
      {waiting.length > 0 ? <p>Waiting for {sayList(waiting.map(nameOf))}</p> : null}
      {failed.length > 0 ? (
        <div role="alert" className="text-destructive-foreground">
          {failed.map((call) => (
            <p key={call.bot}>
              {nameOf(call.bot)}: {call.problem ?? "It could not be called."}
            </p>
          ))}
          {problem ? <p>{problem}</p> : null}
        </div>
      ) : null}
      {/* A bot that left the chat can't be called. */}
      {failed.some(({ bot }) => room.bots.includes(bot)) ? (
        <TextButton onClick={() => void (busy || run(() => theRoom.callAgain(message.id)))}>
          Try again
        </TextButton>
      ) : null}
      {message.held && !later.some(({ from }) => from === null) ? (
        <p>
          The bots have answered each other {ROOM_MAX_RELAYS} times, so this one was not passed on.
          Write something to let them go on.
        </p>
      ) : null}
    </div>
  );
}
