import { createFileRoute } from "@tanstack/react-router";

import { TeamPage } from "../hyperlattice/team/TeamPage";

export const Route = createFileRoute("/_chat/team")({ component: TeamPage });
