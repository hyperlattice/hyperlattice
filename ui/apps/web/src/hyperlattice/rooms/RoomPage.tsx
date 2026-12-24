import { roomProvider, type Room, type RoomBot, type RoomId } from "@t3tools/contracts";
import { useRouter } from "@tanstack/react-router";
import { EllipsisIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { Button } from "../../components/ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../../components/ui/menu";
import { ownsTitleBar } from "../../env";
import { Initial } from "../Initial";
import { Hint, Problem } from "../people/parts";
import { sayList } from "../people/sharing";
import { DeleteRoom } from "./Delete";
import { RoomComposer } from "./RoomComposer";
import { RoomDialog } from "./RoomDialog";
import { RoomMessages } from "./RoomMessages";
import { botsOf, theRoom, useRoomPage, useRooms } from "./rooms";

const PAGE = 60;

/** A group chat with your bots. */
export function RoomPage({ id, you }: { id: RoomId; you: string }) {
  const known = useRooms();
  const [limit, setLimit] = useState(PAGE);
  const { page, problem } = useRoomPage(id, limit);
  const list = useRef<HTMLDivElement>(null);
  const room = known?.rooms.find((other) => other.id === id);
  useRead(id, page === null ? 0 : (room?.unread ?? 0));

  if (!known || !room) {
    return (
      <>
        <WorkspacePageHeader electron={ownsTitleBar} className="border-b">
          <h1 className="font-semibold text-sm">Group chat</h1>
        </WorkspacePageHeader>
        <div className="mx-auto w-full max-w-md px-4 py-10">
          <Hint>
            {known ? "This group chat was deleted." : (problem ?? "Looking for this group chat…")}
          </Hint>
        </div>
      </>
    );
  }
  const bots = botsOf(room, known.bots);
  return (
    <>
      <WorkspacePageHeader electron={ownsTitleBar} className="border-b">
        <Initial name={room.name} className="size-6 shrink-0 rounded-[28%]" />
        <h1 className="truncate font-semibold text-sm">{room.name}</h1>
        <span className="min-w-0 flex-1 truncate text-muted-foreground text-xs">
          {bots.length === 0 ? "No participants" : sayList(bots.map(({ name }) => name))}
        </span>
        <More room={room} />
      </WorkspacePageHeader>
      {/* Turned around, it stays at the newest message. */}
      <div ref={list} className="flex min-h-0 flex-1 flex-col-reverse overflow-y-auto">
        <div className="mx-auto w-full max-w-4xl py-4">
          {page?.more ? (
            <div className="flex justify-center py-2">
              <Button size="sm" variant="ghost" onClick={() => setLimit(limit + PAGE)}>
                Show older messages
              </Button>
            </div>
          ) : null}
          {page?.messages.length === 0 ? <Start room={room} bots={bots} /> : null}
          <RoomMessages messages={page?.messages ?? []} room={room} bots={known.bots} you={you} />
        </div>
      </div>
      <div className="mx-auto w-full max-w-4xl">
        {problem ? (
          <div className="px-4 pb-1.5">
            <Problem>{problem}</Problem>
          </div>
        ) : null}
        <RoomComposer
          room={id}
          name={room.name}
          bots={bots}
          onSent={() => list.current?.scrollTo({ top: 0 })}
        />
      </div>
    </>
  );
}

const Start = ({ room, bots }: { room: Room; bots: readonly RoomBot[] }) => (
  <div className="px-4 py-6">
    <Initial name={room.name} className="size-12 rounded-[28%]" />
    <p className="pt-3 font-semibold">{room.name}</p>
    <Hint>
      This is the start of the chat.{" "}
      {bots.length === 0
        ? "Add an AI to start chatting."
        : bots.length === 1 && bots[0] && !roomProvider(bots[0].url)
          ? `Everything you write here goes to ${bots[0].name}.`
          : "Select a name below or type @ to mention an AI."}
    </Hint>
  </div>
);

const isWatched = () => document.visibilityState === "visible" && document.hasFocus();

/** Marks the chat on screen as read while someone looks. */
function useRead(room: RoomId, unread: number) {
  useEffect(() => {
    if (unread === 0) return;
    const mark = () => {
      if (isWatched()) void theRoom.read(room).catch(() => undefined);
    };
    mark();
    window.addEventListener("focus", mark);
    document.addEventListener("visibilitychange", mark);
    return () => {
      window.removeEventListener("focus", mark);
      document.removeEventListener("visibilitychange", mark);
    };
  }, [room, unread]);
}

function More({ room }: { room: Room }) {
  const { history } = useRouter();
  const [edited, setEdited] = useState(false);
  const [deleted, setDeleted] = useState(false);
  return (
    <>
      <Menu>
        <MenuTrigger
          render={<Button size="icon-sm" variant="ghost" aria-label="Group chat options" />}
        >
          <EllipsisIcon />
        </MenuTrigger>
        <MenuPopup align="end">
          <MenuItem onClick={() => setEdited(true)}>Edit…</MenuItem>
          <MenuItem variant="destructive" onClick={() => setDeleted(true)}>
            Delete…
          </MenuItem>
        </MenuPopup>
      </Menu>
      <RoomDialog opened={edited ? room.id : null} close={() => setEdited(false)} />
      <DeleteRoom
        room={deleted ? room : null}
        close={() => setDeleted(false)}
        onDeleted={() => history.push("/messages")}
      />
    </>
  );
}
