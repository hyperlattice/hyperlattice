import { createFileRoute } from "@tanstack/react-router";

import { AppsPage, type AppsSearch } from "../hyperlattice/apps/AppsPage";

const ID = /^[A-Za-z0-9-]{1,64}$/;

export const Route = createFileRoute("/_chat/apps")({
  validateSearch: ({
    app,
    session,
    machine,
    start,
    thread,
  }: Record<string, unknown>): AppsSearch => ({
    session: typeof session === "string" && ID.test(session) ? session : undefined,
    machine: typeof machine === "string" && ID.test(machine) ? machine : undefined,
    app: typeof app === "string" && ID.test(app) ? app : undefined,
    start: typeof start === "string" ? start : undefined,
    thread: typeof thread === "string" && ID.test(thread) ? thread : undefined,
  }),
  component: function AppsRoute() {
    return <AppsPage search={Route.useSearch()} />;
  },
});
