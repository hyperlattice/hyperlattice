/**
 * When you last looked at a thread, on this computer. The server's `lastVisitedAt` can't tell: it is
 * one mark per thread, which everyone who opens that thread moves.
 */
export type Visit = {
  /** When you left, by this computer's clock. `null` if that is not known. */
  at: number | null;
  /** The thread's last change that you could see, by its own device's clock. */
  seen: number;
};

const KEY = "hyperlattice.visits";
const KEPT = 300;

function readAll(): [string, number, number][] {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(KEY) ?? "[]");
    if (!Array.isArray(stored)) return [];
    return stored.filter(
      (entry): entry is [string, number, number] =>
        Array.isArray(entry) &&
        typeof entry[0] === "string" &&
        Number.isFinite(entry[1]) &&
        Number.isFinite(entry[2]),
    );
  } catch {
    return [];
  }
}

export function readVisit(thread: string): Visit | null {
  const found = readAll().find(([key]) => key === thread);
  return found ? { at: found[1], seen: found[2] } : null;
}

/** Newest first, so that the threads you left longest ago are forgotten. */
export function saveVisit(thread: string, at: number, seen: number) {
  const rest = readAll().filter(([key]) => key !== thread);
  try {
    localStorage.setItem(KEY, JSON.stringify([[thread, at, seen], ...rest].slice(0, KEPT)));
  } catch {
    // A full storage only costs a summary.
  }
}
