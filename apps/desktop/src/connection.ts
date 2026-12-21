import { invoke } from "@tauri-apps/api/core";
import * as v from "valibot";
import { type Call, type Cursor, type Event, Message } from "./protocol";

const Endpoint = v.object({ address: v.string(), token: v.string() });

type Waiting = { resolve: (result: unknown) => void; reject: (error: Error) => void };

export type Handlers = {
  event: (event: Event) => void;
  /** Events were dropped, so state built from them is out of date. */
  reset: (cursor: Cursor) => void;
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
      const message = v.parse(Message, JSON.parse(data));
      if ("event" in message) {
        handlers.event(message.event);
      } else if ("reset" in message) {
        handlers.reset(message.reset);
      } else if ("reply" in message) {
        this.#take(message.reply.id)?.resolve(message.reply.result);
      } else {
        this.#take(message.error.id)?.reject(new Error(message.error.message));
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
    await connection.call({ method: "hello", params: { token } }, v.unknown());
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

  #take(id: number) {
    const waiting = this.#waiting.get(id);
    this.#waiting.delete(id);
    return waiting;
  }
}
