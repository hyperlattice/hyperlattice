import {
  DEFAULT_SERVER_SETTINGS,
  roomAgent,
  roomAgentDrivers,
  type RoomBot,
} from "@t3tools/contracts";

import { providerAuthLabel } from "../../components/settings/providerStatus";
import {
  getDefaultProviderInstanceModel,
  type ProviderInstanceEntry,
} from "../../providerInstances";
import {
  useEnvironmentProvidersIgnoringCheckedAt,
  useEnvironments,
  usePrimaryEnvironmentId,
} from "../../state/environments";
import { startAgents } from "../shell/agents";

export type Participant = {
  agent: ProviderInstanceEntry;
  /** What it runs on, such as "Claude Max". */
  plan: string;
  /** Its answers are paid for one by one, because it is signed in with a key and not with a plan. */
  billed: boolean;
  models: { slug: string; name: string }[];
  /** The one it starts with. */
  model: string;
};

/** The agents of this computer that can take part in a group chat with your own sign-in. */
export function useParticipants(): Participant[] {
  const primary = usePrimaryEnvironmentId();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const settings = useEnvironments().environments.find(
    ({ environmentId }) => environmentId === primary,
  )?.serverConfig?.settings;
  const found = primary === null ? undefined : providers.get(primary);
  return startAgents(found, settings ?? DEFAULT_SERVER_SETTINGS).ready.flatMap((agent) => {
    const { snapshot, instanceId } = agent;
    if (!roomAgentDrivers.includes(agent.driverKind) || snapshot.supportsTextGeneration === false) {
      return [];
    }
    const models = agent.models.filter((model) => model.supportsTextGeneration !== false);
    const usual = getDefaultProviderInstanceModel(found ?? [], instanceId);
    const model = models.find(({ slug }) => slug === usual)?.slug ?? models[0]?.slug;
    if (!model) return [];
    return [
      {
        agent,
        plan: providerAuthLabel(snapshot.auth) ?? "Your sign-in",
        billed: /^(?:api[-_]?key|customEndpoint|amazonBedrock)$/i.test(snapshot.auth.type ?? ""),
        models: models.map(({ slug, name }) => ({ slug, name })),
        model,
      },
    ];
  });
}

/** Which of them a saved participant is. */
export const participantOf = (bot: Pick<RoomBot, "url">, all: readonly Participant[]) => {
  const id = roomAgent(bot.url)?.instanceId;
  return id === undefined ? null : (all.find(({ agent }) => agent.instanceId === id) ?? null);
};

/** No two participants can have the same name, and a name can't have an `@`. */
export function freeName(wanted: string, bots: readonly Pick<RoomBot, "name">[]) {
  const taken = new Set(["everyone", "owner", ...bots.map(({ name }) => name.toLowerCase())]);
  const base = wanted.replaceAll("@", "").trim().slice(0, 36) || "AI";
  let name = base;
  for (let count = 2; taken.has(name.toLowerCase()); count += 1) name = `${base} ${count}`;
  return name;
}
