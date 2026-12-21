import { useEffect, useState } from "react";
import { describe, type Snapshot } from "./daemon";
import { Chat, type ChatItem, type Thread } from "./protocol";

const PAGE = 400;
const OWN_MS = 800;
/** Also tells the owner that someone is still here, so it stays under the daemon's limit. */
const OTHER_MS = 2000;
const HIDDEN_MS = 6000;

export type Conversation = Omit<Chat, "items"> & { items: readonly ChatItem[] };

/** Keeps the objects that did not change, so that their rows don't render again. */
function merge(old: readonly ChatItem[], next: ChatItem[]) {
  const known = new Map(old.map((item) => [item.seq, item]));
  return next.map((item) => {
    const before = known.get(item.seq);
    return before && JSON.stringify(before) === JSON.stringify(item) ? before : item;
  });
}

/** A thread's conversation, read again whenever its session log grows. */
export function useChat({ id, machine }: Thread, own: boolean, { link }: Snapshot) {
  const [chat, setChat] = useState<Conversation | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [limit, setLimit] = useState(PAGE);

  useEffect(() => {
    if (link.kind !== "live") return;
    let current = true;
    let known: string | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ask = async () => {
      try {
        const { items, ...rest } = await link.connection.call(
          { method: "chat", params: { machine, thread: id, known, limit } },
          Chat,
        );
        if (!current) return;
        known = rest.version;
        setChat((old) => {
          const before = old?.items ?? [];
          return {
            ...rest,
            // The daemon only says this when it reads the log.
            earlier: items ? rest.earlier : (old?.earlier ?? false),
            items: items ? merge(before, items) : before,
          };
        });
        setProblem(null);
      } catch (error) {
        if (!current) return;
        known = null;
        setProblem(describe(error));
        // The owner may have closed the chat. It must not stay on the screen.
        if (!own) setChat(null);
      }
      timer = setTimeout(() => void ask(), document.hidden ? HIDDEN_MS : own ? OWN_MS : OTHER_MS);
    };
    void ask();
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [link, id, machine, own, limit]);

  return { chat, problem, loadEarlier: () => setLimit((limit) => limit + PAGE) };
}
