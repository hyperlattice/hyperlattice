import { invoke } from "@tauri-apps/api/core";
import * as v from "valibot";
import { Answer, type Call, Push } from "./protocol";

const Endpoint = v.object({ address: v.string(), token: v.string() });

type Waiting = { resolve: (result: unknown) => void; reject: (error: Error) => void };

export type Handlers = {
  push: (push: Push) => void;
  closed: () => void;
};

/** One authenticated WebSocket to the daemon. */
export class Connection {
  #socket: WebSocket;
  #next = 1;
  #waiting = new Map<number, Waiting>();

  private constructor(socket: WebSocket, handlers: Handlers) {
    this.#socket = socket;
    socket.onmessage = ({ data }) => {
      const message: unknown = JSON.parse(data);
      const answer = v.safeParse(Answer, message);
      if (!answer.success) {
        const push = v.safeParse(Push, message);
        // A newer daemon may send messages or events that this app doesn't know.
        if (push.success) handlers.push(push.output);
      } else if ("reply" in answer.output) {
        const { id, result } = answer.output.reply;
        this.#take(id)?.resolve(result);
      } else {
        const { id, message } = answer.output.error;
        this.#take(id)?.reject(new Error(message));
      }
    };
    socket.onclose = () => {
      for (const { reject } of this.#waiting.values()) {
        reject(new Error("The daemon closed the connection."));
      }
      this.#waiting.clear();
      handlers.closed();
    };
  }

  /** With `start`, starts the daemon if it is not running. */
  static async open({ start, handlers }: { start: boolean; handlers: Handlers }) {
    const { address, token } = v.parse(Endpoint, await invoke("attach", { start }));
    const socket = new WebSocket(`ws://${address}/`);
    await new Promise<void>((resolve, reject) => {
      socket.onopen = () => resolve();
      socket.onerror = () => reject(new Error("Could not connect to the daemon."));
    });
    const connection = new Connection(socket, handlers);
    try {
      const greeting = await connection.call(
        { method: "hello", params: { token } },
        v.object({ protocol: v.number() }),
      );
      if (greeting.protocol !== 4) {
        throw new Error(
          "Restart the daemon with the same Hyperlattice version as the desktop app.",
        );
      }
    } catch (error) {
      connection.close();
      throw error;
    }
    return connection;
  }

  async call<Schema extends v.GenericSchema>(
    call: Call,
    schema: Schema,
  ): Promise<v.InferOutput<Schema>> {
    const id = this.#next++;
    const result = await new Promise<unknown>((resolve, reject) => {
      if (this.#socket.readyState !== WebSocket.OPEN) {
        reject(new Error("The daemon is not connected."));
        return;
      }
      this.#waiting.set(id, { resolve, reject });
      this.#socket.send(JSON.stringify({ id, ...call }));
    });
    return v.parse(schema, result);
  }

  close() {
    this.#socket.close();
  }

  #take(id: number) {
    const waiting = this.#waiting.get(id);
    this.#waiting.delete(id);
    return waiting;
  }
}
