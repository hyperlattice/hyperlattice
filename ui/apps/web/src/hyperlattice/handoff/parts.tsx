import type { Links } from "../links";
import type { Person } from "../people-state";

/** Under a field that takes more than can be sent, so that nothing pasted is cut unseen. */
export function TooLong({ by }: { by: number }) {
  if (by === 0) return null;
  return (
    <p role="status" className="text-destructive-foreground text-xs">
      {by === 1 ? "1 character" : `${by} characters`} too long
    </p>
  );
}

/** Why someone doesn't get a message at once. */
export function delayOf(links: Links | null, person: Person | undefined) {
  if (links?.paused) return "Sharing is paused, so this waits until you resume it.";
  if (!person || person.devices.some(({ online }) => online)) return null;
  return "They are offline now, and get it when they are back.";
}
