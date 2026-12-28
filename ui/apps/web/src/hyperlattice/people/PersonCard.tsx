import type { ScopedThreadRef } from "@t3tools/contracts";

import { Button } from "../../components/ui/button";
import { Avatar } from "./Avatar";
import type { Person } from "../people-state";
import { useOwnAgents } from "./parts";
import { guestLinks, sayReach, theyCanUse, youCanUse } from "./sharing";

const SHOWN = 4;

export function stateOf(person: Person) {
  const working = person.devices.reduce((sum, device) => sum + device.working.length, 0);
  const online = person.devices.some((device) => device.online);
  return {
    online,
    working,
    label: !online ? "Offline" : working > 0 ? `${working} working` : "Online",
  };
}

/** Who someone is, what they work on now, and whose AI each of you may use. */
export function PersonCard({
  person,
  onOpenThread,
  onMessage,
  onChooseAi,
}: {
  person: Person;
  onOpenThread: (thread: ScopedThreadRef) => void;
  onMessage: () => void;
  onChooseAi: () => void;
}) {
  const mine = useOwnAgents();
  const working = person.devices.flatMap((device) => device.working);
  const { online, label } = stateOf(person);
  const extra = working.length - SHOWN;
  return (
    <div className="w-72 text-sm">
      <div className="flex items-center gap-2.5 p-3">
        <Avatar
          person={person.key}
          name={person.name}
          asleep={!online}
          className="size-9 shrink-0 rounded-[28%]"
        />
        <div className="min-w-0 flex-1">
          <p className="wrap-break-word font-medium leading-snug">
            {person.name}
            {person.you ? <span className="text-muted-foreground"> (you)</span> : null}
          </p>
          <p className="text-muted-foreground text-xs">{label}</p>
        </div>
        {person.you ? null : (
          <Button size="xs" variant="outline" onClick={onMessage}>
            Message
          </Button>
        )}
      </div>
      {working.length > 0 ? (
        <div className="border-t border-border/65 p-1">
          <p className="px-2 pt-1 pb-0.5 text-muted-foreground text-xs">Working now</p>
          <ul>
            {working.slice(0, SHOWN).map((thread) => (
              <li key={`${thread.environmentId}:${thread.threadId}`}>
                <button
                  type="button"
                  onClick={() => onOpenThread(thread)}
                  className="flex w-full cursor-pointer items-center gap-2 rounded-md px-2 py-1 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <span aria-hidden className="size-1.5 shrink-0 rounded-full bg-info" />
                  <span className="truncate">{thread.title}</span>
                </button>
              </li>
            ))}
          </ul>
          {extra > 0 ? (
            <p className="px-2 pb-1 text-muted-foreground text-xs">and {extra} more</p>
          ) : null}
        </div>
      ) : null}
      {person.you ? null : (
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 border-t border-border/65 p-3 text-xs">
          <dt className="text-muted-foreground">You can use</dt>
          <dd>{sayReach(youCanUse(person), "you")}</dd>
          <dt className="text-muted-foreground">They can use</dt>
          <dd>
            {sayReach(theyCanUse(person, mine), "they")}
            {guestLinks(person).length > 0 ? (
              <button
                type="button"
                onClick={onChooseAi}
                className="ms-1.5 cursor-pointer rounded-sm text-muted-foreground underline underline-offset-2 outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
              >
                Change
              </button>
            ) : null}
          </dd>
        </dl>
      )}
    </div>
  );
}
