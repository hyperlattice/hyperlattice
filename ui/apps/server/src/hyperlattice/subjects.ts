import type { AuthenticatedSession } from "../auth/EnvironmentAuth.ts";

/** How the daemon signs in the devices that are linked to this one. */
const DEVICE = "hyperlattice-device:";
const GUEST = "hyperlattice-guest:";

/** Someone else's device. */
export const isGuest = (subject: string) => subject.startsWith(GUEST);
/** The guest's link, as the daemon's files name it. */
export const guestLink = (subject: string) =>
  isGuest(subject) ? subject.slice(GUEST.length) : null;
/** Linked devices stay connected, so their sessions renew the way pairing links do. */
export const isLinked = (subject: string) => subject.startsWith(DEVICE) || isGuest(subject);

/** What a session may do outside the main socket, where guest.ts can't check a guest's requests: nothing. */
export const offSocket = (session: AuthenticatedSession): AuthenticatedSession =>
  isGuest(session.subject) ? { ...session, scopes: [] } : session;
