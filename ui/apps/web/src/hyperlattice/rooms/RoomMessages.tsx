import {
  type BotId,
  type Room,
  type RoomBot,
  type RoomMessage,
  ROOM_MAX_RELAYS,
} from "@t3tools/contracts";
import { CopyIcon } from "lucide-react";
import type { ReactNode } from "react";

import ChatMarkdown from "../../components/ChatMarkdown";
import { Button } from "../../components/ui/button";
import { SharedTooltipTrigger } from "../../components/ui/shared-tooltip";
import { cn } from "../../lib/utils";
import { formatShortTimestamp } from "../../timestampFormat";
import { Avatar } from "../people/Avatar";
import { useAction } from "../links";
import { TextButton } from "../people/parts";
import { sayList } from "../people/sharing";
import { dayOf } from "../talk/order";
import { copyMessage, useMessageDisplay } from "../talk/useMessageDisplay";
import { roomEntries } from "./messages";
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
  const display = useMessageDisplay();
  return (
    <ol className="flex flex-col">
      {roomEntries(messages, context.room.bots).map(({ message, headed, waiting, held }) => (
        <Row
          key={message.id}
          display={display}
          message={message}
          name={message.from === null ? you : message.name}
          headed={headed}
          waiting={waiting}
          held={held}
          {...context}
        />
      ))}
    </ol>
  );
}

/** A message that stayed the same renders again only while there is something to say of its calls. */
function Row({
  display,
  message,
  name,
  headed,
  waiting,
  held,
  room,
  bots,
}: {
  display: ReturnType<typeof useMessageDisplay>;
  message: RoomMessage;
  name: string;
  headed: boolean;
  waiting: readonly BotId[];
  held: boolean;
} & Context) {
  const pending = message.calls.some(({ state }) => state !== "called");
  return (
    <li>
      <Bubble display={display} message={message} name={name} headed={headed}>
        {pending || waiting.length > 0 || held ? (
          <Calls message={message} waiting={waiting} held={held} room={room} bots={bots} />
        ) : null}
      </Bubble>
    </li>
  );
}

/** Looks like a message between people, in talk/Messages.tsx. */
function Bubble({
  display,
  message,
  name,
  headed,
  children,
}: {
  display: ReturnType<typeof useMessageDisplay>;
  message: RoomMessage;
  name: string;
  headed: boolean;
  children: ReactNode;
}) {
  const at = new Date(message.at).toISOString();
  const time = formatShortTimestamp(at, display.format);
  const day = dayOf(at);
  return (
    <article
      aria-label={`${name}, ${day}, ${time}`}
      className={cn(
        "group/message relative flex gap-3 px-4 py-1 hover:bg-accent/50",
        headed && "mt-3",
      )}
    >
      <div className="w-9 shrink-0">
        {headed ? (
          <Avatar
            person={message.from === null ? "you" : undefined}
            name={name}
            className="mt-0.5 size-9 rounded-[28%]"
          />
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
              {day}, {time}
            </time>
          </p>
        ) : null}
        <ChatMarkdown
          text={message.text}
          cwd={undefined}
          environmentId={display.environment}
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
              onClick={() => copyMessage(message.text)}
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
  waiting,
  held,
  room,
  bots,
}: { message: RoomMessage; waiting: readonly BotId[]; held: boolean } & Context) {
  const { busy, problem, run } = useAction();
  const nameOf = (id: string) => bots.find((bot) => bot.id === id)?.name ?? "Bot";
  const calling = message.calls.filter(({ state }) => state === "calling");
  const failed = message.calls.filter(({ state }) => state === "failed");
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
      {held ? (
        <p>
          The bots have answered each other {ROOM_MAX_RELAYS} times, so this one was not passed on.
          Write something to let them go on.
        </p>
      ) : null}
    </div>
  );
}
