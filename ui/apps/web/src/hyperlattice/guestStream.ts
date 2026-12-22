import { GUEST_STREAM_REFUSED } from "@t3tools/contracts";

const RETRY = 2000;

/**
 * Reads one of the guest page's event streams. Through a temporary public address those arrive
 * over a WebSocket, see apps/server/src/hyperlattice/quickTunnel.ts.
 */
export function openGuestStream(
  path: string,
  on: { message: (data: string) => void; refused: () => void },
): () => void {
  if (!window.location.hostname.endsWith(".trycloudflare.com")) {
    const source = new EventSource(path);
    source.addEventListener("message", ({ data }) => on.message(String(data)));
    source.addEventListener("error", () => {
      if (source.readyState === EventSource.CLOSED) on.refused();
    });
    return () => source.close();
  }
  let closed = false;
  let socket: WebSocket | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const connect = () => {
    socket = new WebSocket(new URL(path, `wss://${window.location.host}`));
    socket.addEventListener("message", ({ data }) => on.message(String(data)));
    socket.addEventListener("close", ({ code }) => {
      if (closed) return;
      if (code === GUEST_STREAM_REFUSED) on.refused();
      else timer = setTimeout(connect, RETRY);
    });
  };
  connect();
  return () => {
    closed = true;
    clearTimeout(timer);
    socket?.close();
  };
}
