import { createFileRoute } from "@tanstack/react-router";

import { HostedEmptyState } from "../components/HostedEmptyState";
import { Launcher } from "../hyperlattice/shell/Launcher";
import { startSearch } from "../hyperlattice/shell/newThread";
import { useEnvironments } from "../state/environments";

function ChatIndexRouteView() {
  const { authGateState } = Route.useRouteContext();
  const search = Route.useSearch();
  const { environments, isReady } = useEnvironments();

  if (authGateState.status === "hosted-static") {
    if (!isReady) return null;
    if (environments.length === 0) return <HostedEmptyState />;
  }

  return <Launcher search={search} />;
}

export const Route = createFileRoute("/_chat/")({
  validateSearch: startSearch,
  component: ChatIndexRouteView,
});
