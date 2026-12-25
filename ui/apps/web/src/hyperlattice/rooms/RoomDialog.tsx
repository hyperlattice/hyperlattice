import {
  type BotId,
  type Room,
  type RoomBot,
  type RoomId,
  ROOM_CHECK_INS,
  ROOM_MAX_BOTS,
  roomAgent,
  roomAgentUrl,
  roomProvider,
} from "@t3tools/contracts";
import { PlusIcon } from "lucide-react";
import { type ReactNode, useId, useState } from "react";

import { ProviderInstanceIcon } from "../../components/chat/ProviderInstanceIcon";
import { Button } from "../../components/ui/button";
import { Checkbox } from "../../components/ui/checkbox";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../components/ui/dialog";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { cn } from "../../lib/utils";
import { AppIcon } from "../apps/AppIcon";
import { Initial } from "../Initial";
import { useAction } from "../links";
import { Hint, Problem } from "../people/parts";
import { freeName, type Participant, participantOf, useParticipants } from "./agents";
import { BotForm, NameField } from "./BotForm";
import { newBotId, newRoomId, theRoom, useRooms } from "./rooms";

export type OpenedRoom = "new" | RoomId;

const OFF = 0;
const CHECK_INS = [
  { value: OFF, label: "Off" },
  ...ROOM_CHECK_INS.map((hours) => ({
    value: hours as number,
    label: hours === 1 ? "Every hour" : `Every ${hours} hours`,
  })),
];

/** Makes a group chat, or changes one. */
export function RoomDialog({
  opened,
  close,
  onCreated,
}: {
  opened: OpenedRoom | null;
  close: () => void;
  onCreated?: (id: RoomId) => void;
}) {
  const room = useRooms()?.rooms.find(({ id }) => id === opened) ?? null;
  // It may be deleted while its dialog is open.
  const open = opened === "new" || room !== null;
  return (
    <Dialog open={open} onOpenChange={(next) => !next && close()}>
      {open ? (
        <Content key={opened} room={room} close={close} {...(onCreated ? { onCreated } : {})} />
      ) : null}
    </Dialog>
  );
}

function Content({
  room,
  close,
  onCreated,
}: {
  room: Room | null;
  close: () => void;
  onCreated?: (id: RoomId) => void;
}) {
  const bots = useRooms()?.bots ?? [];
  const [id] = useState(() => room?.id ?? newRoomId());
  const [name, setName] = useState(room?.name ?? "");
  const [chosen, setChosen] = useState<readonly BotId[]>(room?.bots ?? []);
  const [checkIn, setCheckIn] = useState<number>(room?.checkIn ?? OFF);
  const [bot, setBot] = useState<RoomBot | "new" | null>(null);
  const { busy, problem, run } = useAction();
  const often = useId();
  const full = chosen.length >= ROOM_MAX_BOTS;
  const participants = useParticipants();
  // Those you are signed in to need no setup, so they are here before they were ever used.
  const unused = participants.filter(
    ({ agent }) => !bots.some(({ url }) => roomAgent(url)?.instanceId === agent.instanceId),
  );
  // They get their ID here, and are saved with the chat.
  const [ids, setIds] = useState<Readonly<Record<string, BotId>>>({});
  const choose = (bot: BotId, on: boolean) =>
    setChosen((before) => (on ? [...before, bot] : before.filter((other) => other !== bot)));

  if (bot !== null) {
    return (
      <BotForm
        key={bot === "new" ? bot : bot.id}
        bot={bot === "new" ? null : bot}
        back={() => setBot(null)}
        onSaved={(saved) => {
          if (bot === "new" && !full) setChosen([...chosen, saved]);
          setBot(null);
        }}
        onDeleted={(gone) => {
          setChosen(chosen.filter((other) => other !== gone));
          setBot(null);
        }}
      />
    );
  }
  const save = async () => {
    const done = await run(async () => {
      const named = [...bots];
      for (const { agent, model } of unused) {
        const added = ids[agent.instanceId];
        if (!added || !chosen.includes(added)) continue;
        const bot = {
          id: added,
          name: freeName(agent.displayName, named),
          url: roomAgentUrl({ instanceId: agent.instanceId, model }),
        };
        await theRoom.saveBot({ ...bot, key: null });
        named.push({ ...bot, hasKey: false, problem: null });
      }
      await theRoom.save({
        id,
        name: name.trim(),
        bots: chosen,
        checkIn: ROOM_CHECK_INS.find((hours) => hours === checkIn) ?? null,
      });
    });
    if (!done) return;
    close();
    if (room === null) onCreated?.(id);
  };
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>{room ? "Edit group chat" : "New group chat"}</DialogTitle>
        <DialogDescription>
          Choose one or more AIs. They answer on the plans you are signed in to. With more than one,
          write @ and a name, or @everyone.
        </DialogDescription>
      </DialogHeader>
      <form
        className="contents"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <DialogPanel>
          <NameField value={name} placeholder="Release" onChange={setName} />
          <section className="space-y-2" aria-label="Participants">
            <h3 className="font-medium text-sm">Participants</h3>
            {bots.length + unused.length === 0 ? (
              <Hint>Sign in to an AI in Settings, or add one with an API key or webhook.</Hint>
            ) : (
              <ul className="max-h-60 divide-y divide-border/65 overflow-y-auto rounded-lg border border-border/65">
                {bots.map((entry) => {
                  const provider = roomProvider(entry.url);
                  const participant = participantOf(entry, participants);
                  const on = chosen.includes(entry.id);
                  return (
                    <Choice
                      key={entry.id}
                      name={entry.name}
                      detail={
                        provider
                          ? "API key"
                          : (participant?.plan ??
                            (roomAgent(entry.url) ? "Not signed in" : "Webhook"))
                      }
                      problem={entry.problem}
                      icon={
                        participant ? (
                          <AgentIcon agent={participant.agent} />
                        ) : provider ? (
                          <AppIcon
                            app={{ name: provider.name, site: null }}
                            className="size-6 shrink-0 rounded-[28%]"
                          />
                        ) : (
                          <Initial name={entry.name} className="size-6 shrink-0 rounded-[28%]" />
                        )
                      }
                      on={on}
                      fixed={busy || (full && !on)}
                      onChange={(next) => choose(entry.id, next)}
                    >
                      <Button
                        size="sm"
                        variant="ghost"
                        aria-label={`Edit ${entry.name}`}
                        onClick={() => setBot(entry)}
                      >
                        Edit
                      </Button>
                    </Choice>
                  );
                })}
                {unused.map(({ agent, plan }) => {
                  const known = ids[agent.instanceId];
                  const on = known !== undefined && chosen.includes(known);
                  return (
                    <Choice
                      key={agent.instanceId}
                      name={agent.displayName}
                      detail={plan}
                      icon={<AgentIcon agent={agent} />}
                      on={on}
                      fixed={busy || (full && !on)}
                      onChange={(next) => {
                        const bot = known ?? newBotId();
                        setIds({ ...ids, [agent.instanceId]: bot });
                        choose(bot, next);
                      }}
                    />
                  );
                })}
              </ul>
            )}
            {full ? <Hint>A chat can have up to {ROOM_MAX_BOTS} participants.</Hint> : null}
            <Button size="sm" variant="outline" onClick={() => setBot("new")}>
              <PlusIcon />
              Add an AI
            </Button>
          </section>
          <section className="space-y-1.5">
            <div className="flex items-center gap-3">
              <h3 id={often} className="min-w-0 flex-1 font-medium text-sm">
                Scheduled check-ins
              </h3>
              <Select
                value={checkIn}
                items={CHECK_INS}
                disabled={busy}
                onValueChange={(next) => next !== null && setCheckIn(next)}
              >
                <SelectTrigger size="compact" className="w-36 min-w-0" aria-labelledby={often}>
                  <SelectValue />
                </SelectTrigger>
                <SelectPopup>
                  {CHECK_INS.map(({ value, label }) => (
                    <SelectItem key={value} value={value}>
                      {label}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </div>
            <p className="text-muted-foreground text-xs">
              {checkIn === OFF
                ? "They only answer when they are called."
                : "They are asked this often whether they have news, while Hyperlattice is open."}{" "}
              Each check-in calls every participant and counts towards its plan or API usage.
            </p>
          </section>
        </DialogPanel>
        <DialogFooter>
          <div className="w-full space-y-2">
            <Problem>{problem}</Problem>
            <Button
              type="submit"
              className="w-full"
              disabled={busy || name.trim() === "" || chosen.length === 0}
            >
              {busy ? "Saving…" : room ? "Save" : "Create group chat"}
            </Button>
          </div>
        </DialogFooter>
      </form>
    </DialogPopup>
  );
}

const AgentIcon = ({ agent }: Pick<Participant, "agent">) => (
  <ProviderInstanceIcon
    driverKind={agent.driverKind}
    displayName={agent.displayName}
    accentColor={agent.accentColor}
    acpRegistryAgentId={agent.acpRegistryAgentId}
    acpRegistryIconUrl={agent.acpRegistryIconUrl}
    iconClassName="size-6 shrink-0"
  />
);

function Choice({
  name,
  detail,
  problem = null,
  icon,
  on,
  fixed,
  onChange,
  children,
}: {
  name: string;
  /** What it runs on. */
  detail: string;
  problem?: string | null;
  icon: ReactNode;
  on: boolean;
  fixed: boolean;
  onChange: (on: boolean) => void;
  children?: ReactNode;
}) {
  const label = useId();
  return (
    <li className="flex items-center gap-1 pe-2">
      <label
        className={cn(
          "flex min-w-0 flex-1 items-center gap-3 px-3 py-2",
          fixed ? "cursor-default" : "cursor-pointer",
        )}
      >
        <Checkbox
          checked={on}
          disabled={fixed}
          aria-labelledby={label}
          onCheckedChange={(next) => onChange(next)}
        />
        {icon}
        <span className="min-w-0 flex-1">
          <span id={label} className="block truncate font-medium text-sm">
            {name}
          </span>
          <span className="block truncate text-muted-foreground text-xs">{detail}</span>
          {problem ? (
            <span className="block text-destructive-foreground text-xs">{problem}</span>
          ) : null}
        </span>
      </label>
      {children}
    </li>
  );
}
