import { createFileRoute } from "@tanstack/react-router";

import { MessagesPage, type MessagesSearch } from "../hyperlattice/talk/MessagesPage";

const ID = /^[0-9a-f-]{36}$/;
const id = (value: unknown) => (typeof value === "string" && ID.test(value) ? value : undefined);

export const Route = createFileRoute("/_chat/messages")({
  validateSearch: (raw: Record<string, unknown>): MessagesSearch => ({
    with: id(raw.with),
    thread: id(raw.thread),
    room: id(raw.room),
  }),
  component: function MessagesRoute() {
    return <MessagesPage search={Route.useSearch()} />;
  },
});
