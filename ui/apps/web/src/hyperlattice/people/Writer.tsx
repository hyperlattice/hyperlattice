import type { EnvironmentId, OrchestrationMessageContext } from "@t3tools/contracts";

import { useHost } from "../people-state";

/** Who wrote a message, if that needs saying. In someone else's thread, unsigned messages are theirs. */
export function useWriter(
  message: {
    readonly context?: OrchestrationMessageContext | undefined;
    readonly createdBy?: string | undefined;
  },
  environmentId: EnvironmentId,
): string | null {
  const host = useHost(environmentId);
  return message.context?.sender?.name ?? (message.createdBy === "agent" ? null : host);
}

/** The name above their message. */
export const Writer = ({ name }: { name: string }) => (
  <p className="me-1 max-w-[80%] truncate text-2xs text-muted-foreground" title={name}>
    {name}
  </p>
);
