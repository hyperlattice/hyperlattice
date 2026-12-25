import "../../index.css";

import {
  BotId,
  calledBots,
  type Room,
  type RoomAction,
  type RoomBot,
  RoomId,
  type RoomMessage,
  RoomMessageId,
  type Rooms,
} from "@t3tools/contracts";
import { useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { install, primary, reset, world } from "../people/testWorld";

/** Stands in for the server in ui/apps/server/src/hyperlattice/roomStore.ts. */
const server = vi.hoisted(() => ({
  request: (_path: string, _action?: unknown): Promise<Response> => Promise.reject(new Error()),
}));
vi.mock("../access", async (original) => ({
  ...(await original<object>()),
  roomsRequest: (_: string, path: string, action?: unknown) => server.request(path, action),
}));
vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  readPrimaryEnvironmentId: () => primary,
  useEnvironments: () => ({ isReady: true, environments: world.environments }),
  useEnvironmentProvidersIgnoringCheckedAt: () => world.providers,
  usePrimaryEnvironmentId: () => primary,
}));
vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useProjects: () => world.projects,
  useQuietThreadShells: () => world.threads,
}));

install();
const { People } = await import("../People");
const { MessagesPage } = await import("../talk/MessagesPage");
const { startTalkNotifications } = await import("../talk/notify");
const { SidebarProvider } = await import("../../components/ui/sidebar");
const { ToastProvider } = await import("../../components/ui/toast");

const uuid = (digit: number) => `00000000-0000-4000-8000-${String(digit).padStart(12, "0")}`;
const GROK = BotId.make(uuid(1));
const CLAUDE = BotId.make(uuid(2));
const ROOM = RoomId.make(uuid(3));
const HOUR = 3_600_000;

let version = 1;
let news = Promise.withResolvers<void>();
let bots: RoomBot[] = [];
let rooms: Omit<Room, "last" | "unread">[] = [];
let messages: (RoomMessage & { room: RoomId; read: boolean })[] = [];
let actions: RoomAction[] = [];
/** Makes the next actions of a kind fail with this. */
let failures: Partial<Record<RoomAction["do"], string>> = {};

function changed() {
  version += 1;
  news.resolve();
  news = Promise.withResolvers();
}

const view = (): Rooms => ({
  version,
  bots,
  rooms: rooms.map((room) => {
    const said = messages.filter((message) => message.room === room.id);
    return { ...room, unread: said.filter(({ read }) => !read).length, last: said.at(-1) ?? null };
  }),
});

const write = (text: string, rest: Partial<(typeof messages)[number]> = {}) => {
  messages = [
    ...messages,
    {
      id: RoomMessageId.make(crypto.randomUUID()),
      room: ROOM,
      from: null,
      name: "",
      text,
      at: Date.now(),
      calls: [],
      held: false,
      read: true,
      ...rest,
    },
  ];
  changed();
};
const says = (from: BotId, text: string, rest: Partial<(typeof messages)[number]> = {}) =>
  write(text, { from, name: bots.find(({ id }) => id === from)!.name, read: false, ...rest });

/** What calls end with. */
function settle(state: "called" | "failed", problem: string | null = null) {
  messages = messages.map((message) => ({
    ...message,
    calls: message.calls.map((call) =>
      call.state === "calling" ? { ...call, state, problem } : call,
    ),
  }));
  changed();
}

function act(action: RoomAction) {
  switch (action.do) {
    case "save bot": {
      const { id, name, url, key } = action;
      const before = bots.find((bot) => bot.id === id);
      const saved = {
        id,
        name,
        url,
        hasKey: key !== null || before?.hasKey === true,
        problem: null,
      };
      bots = [...bots.filter((bot) => bot !== before), saved];
      break;
    }
    case "remove bot":
      bots = bots.filter(({ id }) => id !== action.id);
      rooms = rooms.map((room) => ({ ...room, bots: room.bots.filter((id) => id !== action.id) }));
      break;
    case "save room": {
      const { do: _, ...room } = action;
      rooms = [room, ...rooms.filter(({ id }) => id !== room.id)];
      break;
    }
    case "remove room":
      rooms = rooms.filter(({ id }) => id !== action.id);
      break;
    case "say": {
      const { room, id, text } = action;
      const members = rooms.find((other) => other.id === room)?.bots ?? [];
      const called = calledBots(
        text,
        bots.filter((bot) => members.includes(bot.id)),
        null,
      );
      const calls = called.map((bot) => ({
        bot: bot.id,
        state: "calling" as const,
        problem: null,
      }));
      return write(text, { room, id, calls });
    }
    case "call again":
      messages = messages.map((message) =>
        message.id === action.message
          ? { ...message, calls: message.calls.map((call) => ({ ...call, state: "calling" })) }
          : message,
      );
      break;
    case "read":
      messages = messages.map((message) => ({ ...message, read: true }));
      break;
  }
  changed();
}

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
server.request = async (path, sent) => {
  if (sent) {
    const action = sent as RoomAction;
    actions.push(action);
    const failure = failures[action.do];
    if (failure !== undefined) return json({ message: failure }, 400);
    act(action);
    return json({});
  }
  if (path.startsWith("/messages")) {
    const query = new URLSearchParams(path.split("?")[1]);
    const limit = Number(query.get("limit"));
    const said = messages.filter(({ room }) => room === query.get("room"));
    return json({ messages: said.slice(-limit), more: said.length > limit });
  }
  if (path === `?seen=${version}`) await news.promise;
  return json(view());
};

function App(): ReactNode {
  const { pathname, search } = useLocation();
  return (
    <ToastProvider>
      <SidebarProvider>
        <div className="flex h-dvh w-full bg-background text-foreground">
          <div className="w-64 shrink-0 bg-sidebar text-sidebar-foreground">
            <People
              excluded={new Set()}
              onFilter={() => {}}
              onNewThread={() => {}}
              onOpenThread={() => {}}
              active={null}
            />
          </div>
          {pathname === "/messages" ? <MessagesPage search={search as object} /> : <p>Elsewhere</p>}
        </div>
      </SidebarProvider>
    </ToastProvider>
  );
}

const field = (name: string) => page.getByRole("textbox", { name, exact: true });
const button = (name: string | RegExp) =>
  page.getByRole("button", { name, exact: typeof name === "string" });
const sidebar = () => page.getByRole("region", { name: "Group chats" });
const row = (name: string | RegExp) => sidebar().getByRole("button", { name });
const did = <Kind extends RoomAction["do"]>(kind: Kind) =>
  actions.filter((action) => action.do === kind) as Extract<RoomAction, { do: Kind }>[];

const bot = (id: BotId, name: string, rest: Partial<RoomBot> = {}): RoomBot => ({
  id,
  name,
  url: `https://${name.toLowerCase()}.example.com/hook`,
  hasKey: true,
  problem: null,
  ...rest,
});
const AT = `/messages?room=${ROOM}`;

/** Agents say which models they have once they were asked. */
const withModels = () =>
  reset((next) => {
    const agents = next.providers.get(primary)!.map((agent) => ({
      ...agent,
      models: [{ slug: `${agent.instanceId}-large`, name: "Large", isCustom: false }],
    }));
    next.providers = new Map([[primary, agents]]) as unknown as typeof next.providers;
  });

/** A chat with these bots. */
function chat(...members: RoomBot[]) {
  bots = members;
  rooms = [{ id: ROOM, name: "Release", bots: members.map(({ id }) => id), checkIn: null }];
  changed();
}

beforeEach(async () => {
  await page.viewport(1280, 900);
  reset();
  bots = [];
  rooms = [];
  messages = [];
  failures = {};
  changed();
  actions = [];
  window.dispatchEvent(new Event("focus"));
});

it("makes a chat with the AIs that you are signed in to", async () => {
  withModels();
  await using _ = await render(<App />, { router: "/" });
  await userEvent.click(row("Start a group chat"));
  await userEvent.fill(field("Name"), "Release");
  await expect.element(page.getByText("Claude Max")).toBeVisible();
  // Not Claude Work, where nobody is signed in, nor Cursor, which is off until you turn it on.
  expect(
    page
      .getByRole("checkbox")
      .elements()
      .map((box) => document.getElementById(box.getAttribute("aria-labelledby")!)?.textContent),
  ).toEqual(["Claude", "Codex"]);
  const claude = page.getByRole("checkbox", { name: "Claude" });
  (claude.element() as HTMLElement).focus();
  await userEvent.keyboard(" ");
  await expect.element(claude).toBeChecked();
  await expect.element(claude).toHaveFocus();
  await userEvent.click(page.getByRole("checkbox", { name: "Codex" }));
  await expect.element(page.getByRole("checkbox", { name: "Codex" })).toBeChecked();
  // Nothing is left behind if you change your mind now.
  expect(did("save bot")).toEqual([]);
  await userEvent.click(button("Create group chat"));
  await expect.element(page.getByRole("heading", { name: "Release" })).toBeVisible();
  const saved = did("save bot");
  expect(saved).toMatchObject([
    { name: "Claude", url: expect.stringMatching(/^agent:\/\/claudeAgent\/./), key: null },
    { name: "Codex", url: expect.stringMatching(/^agent:\/\/codex\/./), key: null },
  ]);
  expect(did("save room")[0]?.bots).toEqual(saved.map(({ id }) => id));
});

it("offers your plans first, and API keys second", async () => {
  withModels();
  await using _ = await render(<App />, { router: "/" });
  await userEvent.click(row("Start a group chat"));
  await userEvent.click(button("Add an AI"));
  await expect.element(button("Your subscriptions")).toHaveAttribute("aria-pressed", "true");
  await expect.element(page.getByText(/Runs on Claude Max/)).toBeVisible();
  expect(page.getByLabelText("API key", { exact: true }).elements()).toHaveLength(0);
  await userEvent.click(button("Codex"));
  await expect.element(field("Name")).toHaveValue("Codex");

  await userEvent.click(button("API key"));
  await userEvent.click(button("Gemini"));
  await expect.element(field("Name")).toHaveValue("Gemini");
  await expect.element(button("Add")).toBeDisabled();
  await userEvent.fill(page.getByLabelText("API key", { exact: true }).last(), "secret");
  await userEvent.click(button("Add"));
  await expect.element(page.getByRole("checkbox", { name: "Gemini" })).toBeChecked();
  expect(did("save bot")).toMatchObject([
    { name: "Gemini", url: "ai://gemini/gemini-2.5-flash", key: "secret" },
  ]);
});

it("makes a chat with a new bot", async () => {
  await using _ = await render(<App />, { router: "/" });
  await userEvent.click(row("Start a group chat"));
  await expect.element(field("Name")).toHaveFocus();
  await userEvent.fill(field("Name"), "Release");
  await expect.element(button("Create group chat")).toBeDisabled();

  await userEvent.click(button("Add an AI"));
  await userEvent.click(button("Webhook"));
  await expect.element(page.getByRole("heading", { name: "Add an AI" })).toBeVisible();
  await expect.element(page.getByText(/last 20 messages/)).toBeInTheDocument();
  await expect.element(page.getByText(/temporary Cloudflare address/)).toBeInTheDocument();
  await userEvent.fill(field("Name"), "Grok");
  await userEvent.fill(field("Webhook address"), "http://grok.example.com");
  const key = page.getByLabelText("Key", { exact: true });
  await expect.element(key).toHaveAttribute("type", "password");
  await expect.element(key).toHaveAttribute("autocomplete", "off");
  await userEvent.fill(key, "secret");
  failures = { "save bot": "The webhook's address has to start with https://." };
  await userEvent.click(button("Add"));
  await expect.element(page.getByRole("alert")).toHaveTextContent(failures["save bot"]!);
  await expect.element(key).toHaveValue("secret");
  failures = {};
  await userEvent.fill(field("Webhook address"), "https://grok.example.com/hook");
  await userEvent.keyboard("{Enter}");

  // The chat's form is as it was, with the new bot in it.
  await expect.element(page.getByRole("checkbox", { name: "Grok" })).toBeChecked();
  await expect.element(field("Name")).toHaveValue("Release");
  await userEvent.click(page.getByRole("combobox", { name: "Scheduled check-ins" }));
  await userEvent.click(page.getByRole("option", { name: "Every 4 hours" }));
  await userEvent.click(button("Create group chat"));
  await expect.element(page.getByRole("heading", { name: "Release" })).toBeVisible();
  await expect.element(row(/^Release/)).toHaveAttribute("aria-current", "page");

  const [first, second] = did("save bot");
  // Trying again changes the same bot.
  expect(second).toEqual({
    do: "save bot",
    id: first?.id,
    name: "Grok",
    url: "https://grok.example.com/hook",
    key: "secret",
  });
  expect(did("save room")).toEqual([
    {
      do: "save room",
      id: expect.any(String),
      name: "Release",
      bots: [second?.id],
      checkIn: 4,
    },
  ]);
});

it("sends with Enter, and shows the answer when it comes", async () => {
  chat(bot(GROK, "Grok"));
  await using _ = await render(<App />, { router: AT });
  await expect.element(page.getByText(/Everything you write here goes to Grok\./)).toBeVisible();
  await userEvent.fill(field("Message Release"), "What is new?");
  await userEvent.keyboard("{Shift>}{Enter}{/Shift}In short{Enter}");
  await expect.element(page.getByText("Calling Grok…")).toBeVisible();
  expect(did("say")).toEqual([
    { do: "say", room: ROOM, id: expect.any(String), text: "What is new?\nIn short" },
  ]);
  await expect.element(field("Message Release")).toHaveValue("");
  settle("called");
  await expect.element(page.getByText("Waiting for Grok")).toBeVisible();

  says(GROK, "Two **fixes**, and <b>no</b> html");
  await expect.element(page.getByRole("article", { name: /^Grok, Today/ })).toBeVisible();
  await expect.element(page.getByText("fixes").first()).toBeVisible();
  await expect.element(page.getByText("Waiting for Grok")).not.toBeInTheDocument();
  await vi.waitFor(() => expect(did("read")).toHaveLength(1));
  await expect.element(row(/unread/)).not.toBeInTheDocument();
});

it("counts what was not read, and reads it only in a window with focus", async () => {
  chat(bot(GROK, "Grok"));
  says(GROK, "Good morning");
  using focus = Object.assign(vi.spyOn(document, "hasFocus").mockReturnValue(false), {
    [Symbol.dispose]: () => focus.mockRestore(),
  });
  await using _ = await render(<App />, { router: "/" });
  await userEvent.click(row(/^Release 1 unread/));
  await expect.element(page.getByText("Good morning")).toBeVisible();
  expect(did("read")).toEqual([]);
  focus.mockReturnValue(true);
  window.dispatchEvent(new Event("focus"));
  await expect.element(row(/unread/)).not.toBeInTheDocument();
  expect(did("read")).toEqual([{ do: "read", room: ROOM }]);
});

it("says why a bot was not reached, and calls it again", async () => {
  chat(bot(GROK, "Grok"));
  await using _ = await render(<App />, { router: AT });
  await userEvent.fill(field("Message Release"), "Hello");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText("Calling Grok…")).toBeVisible();
  settle("failed", "It refused the key.");
  await expect.element(page.getByRole("alert")).toHaveTextContent("Grok: It refused the key.");
  await userEvent.click(button("Try again"));
  await expect.element(page.getByText("Calling Grok…")).toBeVisible();
  expect(did("call again")).toEqual([{ do: "call again", message: did("say")[0]?.id }]);
  expect(page.getByRole("alert").elements()).toHaveLength(0);
});

it("keeps what you wrote when it can't be sent, and sends it once", async () => {
  chat(bot(GROK, "Grok"));
  await using _ = await render(<App />, { router: AT });
  failures = { say: "The disk is full." };
  await userEvent.fill(field("Message Release"), "Hello again");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByRole("alert")).toHaveTextContent("The disk is full.");
  // It stays while you look elsewhere.
  await userEvent.click(button("New message"));
  await userEvent.click(row(/^Release/));
  await expect.element(field("Message Release")).toHaveValue("Hello again");
  failures = {};
  await userEvent.keyboard("{Enter}");
  await expect.element(field("Message Release")).toHaveValue("");
  const [first, second] = did("say");
  expect(second).toEqual(first);
});

it("says who a message goes to in a chat with several bots", async () => {
  chat(bot(CLAUDE, "Claude"), bot(GROK, "Grok"));
  await using _ = await render(<App />, { router: AT });
  const goes = page.getByText(/^Goes to/);
  await userEvent.fill(field("Message Release"), "Ship it");
  await expect.element(page.getByText(/^Mention an AI to ask for a reply/)).toBeVisible();
  await userEvent.click(button("Mention Grok"));
  await expect.element(field("Message Release")).toHaveValue("Ship it @Grok ");
  await expect.element(field("Message Release")).toHaveFocus();
  await expect.element(goes).toHaveTextContent("Goes to Grok");
  await userEvent.keyboard("and @claude");
  await expect.element(goes).toHaveTextContent("Goes to Claude and Grok");
  await userEvent.fill(field("Message Release"), "");
  await userEvent.click(button("Mention everyone"));
  await expect.element(goes).toHaveTextContent("Goes to Claude and Grok");
  await userEvent.fill(field("Message Release"), "Just a note");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByRole("article").getByText("Just a note")).toBeVisible();
  expect(page.getByText("Calling").elements()).toHaveLength(0);
});

it("says that bots stopped until you write", async () => {
  chat(bot(CLAUDE, "Claude"), bot(GROK, "Grok"));
  says(GROK, "@Claude your turn", { held: true });
  await using _ = await render(<App />, { router: AT });
  const held = page.getByText(/The bots have answered each other 6 times.*let them go on/);
  await expect.element(held).toBeVisible();
  write("Go on, @Claude");
  await expect.element(held).not.toBeInTheDocument();
});

it("shows older messages when asked", async () => {
  chat(bot(GROK, "Grok"));
  for (let index = 0; index < 70; index += 1) {
    write(`Note ${index}`, { at: Date.now() - (100 - index) * HOUR });
  }
  await using _ = await render(<App />, { router: AT });
  await expect.element(page.getByText("Note 69", { exact: true })).toBeInViewport();
  expect(page.getByText("Note 0", { exact: true }).elements()).toHaveLength(0);
  await userEvent.click(button("Show older messages"));
  await expect.element(page.getByText("Note 0", { exact: true })).toBeInTheDocument();
  await expect.element(button("Show older messages")).not.toBeInTheDocument();
});

it("edits a chat, and never shows a saved key", async () => {
  chat(bot(GROK, "Grok", { problem: "It refused the key." }));
  await using _ = await render(<App />, { router: AT });
  await userEvent.click(button("Group chat options"));
  await userEvent.click(page.getByRole("menuitem", { name: "Edit…" }));
  await expect.element(page.getByText("It refused the key.")).toBeVisible();
  await userEvent.click(button("Edit Grok"));
  const key = page.getByLabelText("Key", { exact: true });
  await expect.element(key).toHaveValue("");
  await expect.element(key).toHaveAttribute("placeholder", "Leave empty to keep the saved key");
  await userEvent.fill(field("Name"), "Grok Bot");
  await userEvent.click(button("Save"));
  await vi.waitFor(() =>
    expect(did("save bot")).toEqual([
      {
        do: "save bot",
        id: GROK,
        name: "Grok Bot",
        url: "https://grok.example.com/hook",
        key: null,
      },
    ]),
  );
  await expect.element(page.getByRole("checkbox", { name: "Grok Bot" })).toBeChecked();
  await userEvent.fill(field("Name"), "Launch");
  await userEvent.click(button("Save"));
  await expect.element(page.getByRole("heading", { name: "Launch" })).toBeVisible();
  expect(did("save room")).toEqual([
    { do: "save room", id: ROOM, name: "Launch", bots: [GROK], checkIn: null },
  ]);
});

it("deletes a bot and a chat after asking", async () => {
  chat(bot(CLAUDE, "Claude"), bot(GROK, "Grok"));
  await using _ = await render(<App />, { router: AT });
  await userEvent.click(row(/^Release/), { button: "right" });
  await userEvent.click(page.getByRole("menuitem", { name: "Edit…" }));
  await userEvent.click(button("Edit Grok"));
  await userEvent.click(button("Delete…"));
  await expect.element(page.getByRole("alertdialog", { name: "Delete Grok?" })).toBeVisible();
  await expect.element(page.getByText(/^It leaves 1 group chat\./)).toBeVisible();
  expect(did("remove bot")).toEqual([]);
  await userEvent.click(button("Delete"));
  await expect.element(page.getByRole("checkbox", { name: "Claude" })).toBeChecked();
  await expect.element(page.getByRole("checkbox", { name: "Grok" })).not.toBeInTheDocument();
  expect(did("remove bot")).toEqual([{ do: "remove bot", id: GROK }]);
  await userEvent.keyboard("{Escape}");

  await userEvent.click(row(/^Release/), { button: "right" });
  await userEvent.click(page.getByRole("menuitem", { name: "Delete…" }));
  await expect.element(page.getByRole("alertdialog", { name: "Delete Release?" })).toBeVisible();
  expect(did("remove room")).toEqual([]);
  await userEvent.click(button("Delete"));
  await expect.element(row("Start a group chat")).toBeVisible();
  expect(did("remove room")).toEqual([{ do: "remove room", id: ROOM }]);
  await expect.element(page.getByText("Who do you want to write to?")).toBeVisible();
});

it("tells of a bot's message when the chat is not on screen", async () => {
  chat(bot(GROK, "Grok"));
  says(GROK, "Old news");
  await using screen = await render(<App />, { router: "/" });
  const stop = startTalkNotifications(screen.router!);
  // It takes what is there when it starts as known.
  write("Hello");
  await expect.element(row(/^Release/)).toHaveAttribute("title", "Hello");
  says(GROK, "The build is **green**");
  await expect.element(page.getByText("Grok in Release")).toBeVisible();
  await expect.element(page.getByText("The build is green")).toBeVisible();
  expect(page.getByText("Old news").elements()).toHaveLength(0);
  await userEvent.click(button("Open"));
  await expect.element(page.getByRole("heading", { name: "Release" })).toBeVisible();
  says(GROK, "And released");
  await expect.element(page.getByText("And released")).toBeVisible();
  await expect.element(page.getByText("Grok in Release")).not.toBeInTheDocument();
  stop();
});
