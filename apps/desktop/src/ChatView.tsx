import { ArrowDown, ArrowUp, CircleAlert, CircleHelp, ListChecks } from "lucide-react";
import {
  type KeyboardEvent,
  memo,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import * as v from "valibot";
import { Outcome, useAction } from "./actions";
import { daemon, type Snapshot } from "./daemon";
import { TOOL_NAMES } from "./format";
import { Markdown } from "./Markdown";
import { personOf } from "./people";
import type { ChatItem, GuestMessage, Reach, Thread, ThreadId } from "./protocol";
import type { Conversation } from "./useChat";
import { Disclosure, type Step, WorkGroup } from "./WorkLog";

/** Closer to the end than this, the chat follows new messages. */
const NEAR_END = 80;
const LONG_MESSAGE = 900;
/** After this, a message that never showed up in the log no longer looks like it is on its way. */
const PENDING_MS = 120_000;

type Turn = { key: number; user: Extract<ChatItem, { kind: "user" }> | null; items: ChatItem[] };
type Block =
  | { kind: "work"; key: number; steps: Step[] }
  | { kind: "item"; key: number; item: Exclude<ChatItem, Step | { kind: "user" }> };

function turnsOf(items: readonly ChatItem[]) {
  const turns: Turn[] = [];
  for (const item of items) {
    const last = turns.at(-1);
    if (item.kind === "user") turns.push({ key: item.seq, user: item, items: [] });
    else if (last) last.items.push(item);
    else turns.push({ key: item.seq, user: null, items: [item] });
  }
  return turns;
}

function blocksOf(items: ChatItem[]) {
  const blocks: Block[] = [];
  for (const item of items) {
    const last = blocks.at(-1);
    if (item.kind === "user") continue;
    if (item.kind !== "tool" && item.kind !== "thought") {
      blocks.push({ kind: "item", key: item.seq, item });
    } else if (last?.kind === "work") last.steps.push(item);
    else blocks.push({ kind: "work", key: item.seq, steps: [item] });
  }
  return blocks;
}

/** What was typed here and has not reached the session log yet. */
type Pending = { text: string; after: number };

export function ChatView({
  thread,
  chat,
  own,
  loadEarlier,
  snapshot,
}: {
  thread: Thread;
  chat: Conversation;
  own: boolean;
  loadEarlier: () => void;
  snapshot: Snapshot;
}) {
  const { items } = chat;
  const [pending, setPending] = useState<Pending | null>(null);
  const turns = useMemo(() => turnsOf(items), [items]);
  const busy = thread.state !== "idle" || chat.sending;
  const person = own ? null : personOf(snapshot.machines.get(thread.machine));

  useEffect(() => {
    if (!pending) return;
    if (chat.problem || items.some(({ kind, seq }) => kind === "user" && seq > pending.after)) {
      setPending(null);
      return;
    }
    const timer = setTimeout(() => setPending(null), PENDING_MS);
    return () => clearTimeout(timer);
  }, [pending, items, chat.problem]);

  const scroller = useRef<HTMLDivElement>(null);
  const [following, setFollowing] = useState(true);
  const before = useRef({ first: 0, height: 0 });
  const first = items[0]?.seq ?? 0;
  const waiting = chat.waiting.length;
  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node) return;
    if (following) node.scrollTop = node.scrollHeight;
    // Older messages were put above the ones on screen, which must not move.
    else if (first < before.current.first) {
      node.scrollTop += node.scrollHeight - before.current.height;
    }
    before.current = { first, height: node.scrollHeight };
  }, [items, pending, waiting, busy, first]);

  const toEnd = () => {
    const node = scroller.current;
    node?.scrollTo({ top: node.scrollHeight, behavior: "smooth" });
  };

  return (
    <div className="chat">
      <div
        className="timeline"
        ref={scroller}
        tabIndex={0}
        role="log"
        aria-label="Chat"
        onScroll={({ currentTarget: node }) =>
          setFollowing(node.scrollHeight - node.scrollTop - node.clientHeight < NEAR_END)
        }
      >
        <div className="lane">
          {chat.earlier && (
            <button type="button" className="quiet earlier" onClick={loadEarlier}>
              Load earlier messages
            </button>
          )}
          {turns.length === 0 && !pending && (
            <p className="detail center">Nothing has been said in this thread yet.</p>
          )}
          {turns.map((turn, index) => (
            <TurnView
              key={turn.key}
              turn={turn}
              live={busy && index === turns.length - 1}
              person={person}
            />
          ))}
          {pending && (
            <div className="user">
              <div className="bubble pending">{pending.text}</div>
              <span className="detail">{chat.reach === "t3_code" ? "Sent to T3 Code" : "Sending…"}</span>
            </div>
          )}
          {busy && (
            <p className="working" role="status">
              {thread.state === "blocked"
                ? own
                  ? `Waiting for you in ${TOOL_NAMES[thread.tool]}`
                  : `Waiting for ${person}`
                : "Working…"}
            </p>
          )}
          {chat.waiting.map((message) => (
            <Guest key={message.id} message={message} own={own} person={person} />
          ))}
        </div>
      </div>
      <div className="dock">
        {!following && (
          <button type="button" className="to-end" aria-label="Scroll to the end" onClick={toEnd}>
            <ArrowDown aria-hidden="true" />
          </button>
        )}
        {chat.problem && (
          <p className="lane callout problem" role="alert">
            {chat.problem}
          </p>
        )}
        <Composer
          thread={thread}
          reach={chat.reach}
          sending={chat.sending}
          person={person}
          onSent={(text) => {
            setFollowing(true);
            if (own) setPending({ text, after: items.at(-1)?.seq ?? -1 });
          }}
        />
      </div>
    </div>
  );
}

const TurnView = memo(
  function TurnView({ turn, live, person }: { turn: Turn; live: boolean; person: string | null }) {
    const [open, setOpen] = useState(false);
    // Once the agent is done, its last words are the answer, and the rest is how it got there.
    const answer = live ? -1 : turn.items.findLastIndex(({ kind }) => kind === "text");
    const work = answer > 0 ? turn.items.slice(0, answer) : [];
    const steps = work.filter(({ kind }) => kind === "tool" || kind === "thought").length;
    const shown = answer > 0 ? turn.items.slice(answer) : turn.items;
    return (
      <section className="turn">
        {turn.user && <UserMessage text={turn.user.text} person={person} />}
        {work.length > 0 && (
          <div className="fold">
            <Disclosure open={open} onToggle={() => setOpen(!open)}>
              {steps === 0 ? "Earlier messages" : steps === 1 ? "Worked: 1 step" : `Worked: ${steps} steps`}
            </Disclosure>
            {open && <Blocks items={work} all />}
          </div>
        )}
        <Blocks items={shown} all={false} />
      </section>
    );
  },
  (a, b) =>
    a.live === b.live &&
    a.person === b.person &&
    a.turn.user === b.turn.user &&
    a.turn.items.length === b.turn.items.length &&
    a.turn.items.every((item, index) => item === b.turn.items[index]),
);

function Blocks({ items, all }: { items: ChatItem[]; all: boolean }) {
  return blocksOf(items).map((block) =>
    block.kind === "work" ? (
      <WorkGroup key={block.key} steps={block.steps} all={all} />
    ) : (
      <Said key={block.key} item={block.item} />
    ),
  );
}

function Said({ item }: { item: Extract<Block, { kind: "item" }>["item"] }) {
  switch (item.kind) {
    case "text":
      return <Markdown text={item.text} />;
    case "plan":
      return (
        <div className="plan">
          <p className="plan-title">
            <ListChecks aria-hidden="true" />
            Plan · {item.steps.filter(({ status }) => status === "Completed").length} of{" "}
            {item.steps.length} done
          </p>
          <ul>
            {item.steps.map((step, index) => (
              <li key={`${index} ${step.content}`} className={step.status.toLowerCase()}>
                {step.content}
              </li>
            ))}
          </ul>
        </div>
      );
    case "question":
      return (
        <div className="callout">
          <CircleHelp aria-hidden="true" />
          <span className="prose">
            <b>{item.text}</b>
            {item.detail && `\n${item.detail}`}
          </span>
        </div>
      );
    case "note":
      return item.failed ? (
        <p className="callout problem">
          <CircleAlert aria-hidden="true" />
          <span className="prose">{item.text}</span>
        </p>
      ) : (
        <p className="divider">
          <span>{item.text}</span>
        </p>
      );
    default: {
      const _exhaustive: never = item;
      return _exhaustive;
    }
  }
}

/** How the daemon introduces a guest's message to the agent. */
const FROM_GUEST = /^Message from (.{1,80}), who joined this chat through Hyperlattice\.[^\n]*\n\n/;

function UserMessage({ text, person }: { text: string; person: string | null }) {
  const [all, setAll] = useState(false);
  const guest = FROM_GUEST.exec(text);
  const body = guest ? text.slice(guest[0].length) : text;
  const long = body.length > LONG_MESSAGE;
  const author = guest?.[1] ?? person;
  return (
    <div className="user">
      {author && <span className={guest ? "from guest" : "from"}>{author}</span>}
      <div className={guest ? "bubble guest" : "bubble"}>
        {long && !all ? `${body.slice(0, LONG_MESSAGE).trimEnd()}…` : body}
        {long && (
          <button type="button" className="link" aria-expanded={all} onClick={() => setAll(!all)}>
            {all ? "Show less" : "Show more"}
          </button>
        )}
      </div>
    </div>
  );
}

/** A message from someone else that has not reached the agent. */
function Guest({
  message,
  own,
  person,
}: {
  message: GuestMessage;
  own: boolean;
  person: string | null;
}) {
  const { progress, busy, run } = useAction();
  const decide = (approve: boolean) =>
    void run(async () => {
      await daemon.admit(message.id, approve);
      return undefined;
    });
  return (
    <div className="user">
      <span className="from guest">
        {own ? `${message.name} wants to tell your agent` : `Waits for ${person} to approve it`}
      </span>
      <div className="bubble guest pending">{message.text}</div>
      {own && (
        <div className="row">
          <Outcome of={progress} />
          <button type="button" disabled={busy} onClick={() => decide(false)}>
            Decline
          </button>
          <button type="button" className="primary" disabled={busy} onClick={() => decide(true)}>
            Send to agent
          </button>
        </div>
      )}
    </div>
  );
}

/** What was typed in each thread and not sent. */
const drafts = new Map<ThreadId, string>();

function placeholder(reach: Reach, thread: Thread, person: string | null) {
  switch (reach) {
    case "t3_code":
    case "resume":
      return "Ask for follow-up changes";
    case "approval":
      return `Write to ${person}'s agent. ${person} approves it first.`;
    case "none":
      return `${TOOL_NAMES[thread.tool]} takes no messages from outside`;
    default: {
      const _exhaustive: never = reach;
      return _exhaustive;
    }
  }
}

function hint(reach: Reach, thread: Thread, busy: boolean) {
  const tool = TOOL_NAMES[thread.tool];
  switch (reach) {
    case "t3_code":
      return busy ? "T3 Code sends this after the current turn" : "Sends through T3 Code";
    case "resume":
      return busy
        ? `${tool} is working. You can write when it is done.`
        : `Continues this session in the background. ${tool} refuses anything it would ask you about, and a terminal that has it open won't show the answer.`;
    case "approval":
      return "The agent only gets this after its owner approves it";
    case "none":
      return `Continue this thread in ${tool}. New messages show up here.`;
    default: {
      const _exhaustive: never = reach;
      return _exhaustive;
    }
  }
}

function Composer({
  thread,
  reach,
  sending,
  person,
  onSent,
}: {
  thread: Thread;
  reach: Reach;
  sending: boolean;
  person: string | null;
  onSent: (text: string) => void;
}) {
  const [draft, setDraft] = useState(() => drafts.get(thread.id) ?? "");
  const input = useRef<HTMLTextAreaElement>(null);
  const { progress, busy, run } = useAction();
  const working = thread.state !== "idle" || sending;
  const blocked = reach === "none" || (reach === "resume" && working);
  const ready = !busy && !blocked && draft.trim() !== "";

  const write = (text: string) => {
    drafts.set(thread.id, text);
    setDraft(text);
  };
  useLayoutEffect(() => {
    const node = input.current;
    if (!node) return;
    node.style.height = "auto";
    node.style.height = `${node.scrollHeight}px`;
  }, [draft]);

  const send = () => {
    if (!ready) return;
    const text = draft.trim();
    void run(async () => {
      await daemon.call(
        { method: "say", params: { machine: thread.machine, thread: thread.id, text } },
        v.null(),
      );
      return undefined;
    }).then((sent) => {
      if (!sent) return;
      write("");
      onSent(text);
    });
  };
  const onKeyDown = (event: KeyboardEvent) => {
    // Enter also confirms a word in Japanese and Chinese input.
    if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
    event.preventDefault();
    send();
  };

  return (
    <form
      className="composer lane"
      onSubmit={(event) => {
        event.preventDefault();
        send();
      }}
    >
      <textarea
        ref={input}
        rows={1}
        value={draft}
        disabled={reach === "none"}
        aria-label="Message"
        placeholder={placeholder(reach, thread, person)}
        onChange={(event) => write(event.target.value)}
        onKeyDown={onKeyDown}
      />
      <div className="composer-bar">
        <span className="chip">{TOOL_NAMES[thread.tool]}</span>
        <span className="detail" title={hint(reach, thread, working)}>
          {hint(reach, thread, working)}
        </span>
        <Outcome of={progress} />
        <button type="submit" className="send" disabled={!ready} aria-label="Send">
          <ArrowUp aria-hidden="true" />
        </button>
      </div>
    </form>
  );
}
