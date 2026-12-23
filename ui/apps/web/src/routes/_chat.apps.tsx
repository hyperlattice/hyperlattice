import { createFileRoute } from "@tanstack/react-router";

import { AppsPage, type AppsSearch } from "../hyperlattice/apps/AppsPage";

const ID = /^[A-Za-z0-9-]{1,64}$/;

export const Route = createFileRoute("/_chat/apps")({
  validateSearch: ({ app }: Record<string, unknown>): AppsSearch => ({
    app: typeof app === "string" && ID.test(app) ? app : undefined,
  }),
  component: function AppsRoute() {
    return <AppsPage search={Route.useSearch()} />;
  },
});
