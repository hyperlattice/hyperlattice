import type { Room, RoomId } from "@t3tools/contracts";
import { useLocation, useRouter } from "@tanstack/react-router";
import { PlusIcon } from "lucide-react";
import { useId, useState } from "react";

import { RelativeTimeLabel } from "../../components/sidebar/SidebarThreadRow";
import { SidebarHeaderIconButton } from "../../components/sidebar/SidebarThreadHeader";
import { useSidebarMobile } from "../../components/ui/sidebar";
import { cn } from "../../lib/utils";
import { readLocalApi } from "../../localApi";
import { Initial } from "../Initial";
import { menuHandlers, type ShowMenu } from "../people/Tile";
import { preview } from "../talk/order";
import { DeleteRoom } from "./Delete";
import { type OpenedRoom, RoomDialog } from "./RoomDialog";
import { roomPath, useRooms } from "./rooms";

const SHOWN = 5;

/** Your group chats with bots, latest first. */
export function RoomList() {
  const rooms = useRooms()?.rooms;
  const { history } = useRouter();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const current = useLocation({
    select: ({ pathname, search }) =>
      pathname === "/messages" ? (search as { room?: string }).room : undefined,
  });
  const [all, setAll] = useState(false);
  const [opened, setOpened] = useState<OpenedRoom | null>(null);
  const [deleted, setDeleted] = useState<Room | null>(null);
  const heading = useId();
  if (!rooms) return null;
  const go = (id: RoomId) => {
    if (isMobile) setOpenMobile(false);
    history.push(roomPath(id));
  };
  const menu =
    (room: Room): ShowMenu =>
    (at, source) =>
      void readLocalApi()
        ?.contextMenu.show(
          [
            { id: "edit", label: "Edit…" },
            { id: "delete", label: "Delete…", destructive: true, separatorBefore: true },
          ],
          at,
          source,
          { minWidth: 160 },
        )
        .then((choice) => {
          if (choice === "edit") setOpened(room.id);
          if (choice === "delete") setDeleted(room);
        });
  // The one on screen stays in view.
  const shown = all ? rooms : rooms.filter(({ id }, index) => index < SHOWN || id === current);
  return (
    <section aria-labelledby={heading} className="px-(--sidebar-content-inset) pb-1">
      <div className="flex h-7 items-center ps-2">
        <h2
          id={heading}
          className="flex-1 select-none font-medium text-sidebar-muted-foreground text-xs"
        >
          Group chats
        </h2>
        <SidebarHeaderIconButton label="New group chat" onClick={() => setOpened("new")}>
          <PlusIcon />
        </SidebarHeaderIconButton>
      </div>
      <ul className={cn("flex flex-col gap-px", all && "max-h-[35vh] overflow-y-auto")}>
        {shown.map((room) => (
          <li key={room.id}>
            <button
              type="button"
              aria-current={current === room.id ? "page" : undefined}
              title={room.last ? preview(room.last.text) : undefined}
              onClick={() => go(room.id)}
              {...menuHandlers(menu(room))}
              className={cn(
                "flex h-8 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-sm outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
                current === room.id && "bg-sidebar-row-active",
              )}
            >
              <Initial name={room.name} className="size-5 shrink-0 rounded-[28%]" />
              <span
                className={cn(
                  "min-w-0 flex-1 truncate",
                  room.unread > 0
                    ? "font-medium text-sidebar-foreground"
                    : "text-sidebar-muted-foreground",
                )}
              >
                {room.name}
              </span>
              {room.unread > 0 ? (
                <span className="font-medium text-warning-foreground text-xs tabular-nums">
                  {room.unread}
                  <span className="sr-only"> unread</span>
                </span>
              ) : null}
              <span className="text-sidebar-muted-foreground text-xs tabular-nums">
                <RelativeTimeLabel
                  timestamp={room.last ? new Date(room.last.at).toISOString() : null}
                />
              </span>
            </button>
          </li>
        ))}
      </ul>
      {rooms.length === 0 ? (
        <button
          type="button"
          onClick={() => setOpened("new")}
          className="w-full cursor-pointer rounded-lg px-2 py-1 text-left text-sidebar-muted-foreground text-xs outline-none hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          Start a group chat
        </button>
      ) : rooms.length > SHOWN ? (
        <button
          type="button"
          onClick={() => setAll(!all)}
          className="cursor-pointer rounded-md px-2 py-1 text-sidebar-muted-foreground text-xs outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          {all ? "Show less" : "Show all"}
        </button>
      ) : null}
      <RoomDialog opened={opened} close={() => setOpened(null)} onCreated={go} />
      <DeleteRoom
        room={deleted}
        close={() => setDeleted(null)}
        onDeleted={({ id }) => {
          if (current === id) history.push("/messages");
        }}
      />
    </section>
  );
}
