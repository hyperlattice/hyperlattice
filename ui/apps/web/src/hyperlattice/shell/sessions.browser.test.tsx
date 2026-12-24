import { afterEach, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../../test/render";

vi.mock("../../state/entities", async (original) => ({
  ...(await original<object>()),
  useQuietThreadShells: () => [{ id: "native" }],
}));

type Call = { method: string; params?: { limit: number; known?: string } };
let asked: string[] = [];
let threads: object[] = [];
let lines: { kind: string; seq: number; text: string }[] = [];
const answers: Record<string, (params: Call["params"]) => unknown> = {
  threads: () => threads,
  machines: () => [
    { id: "here", name: "Studio PC", owner: null, online: true },
    { id: "away", name: "Laptop", owner: "Sam", online: false },
  ],
  chat: (params) => {
    const { limit = 0, known } = params ?? {};
    const version = `${limit} ${lines.length}`;
    return {
      version,
      items: version === known ? null : lines.slice(-limit),
      earlier: lines.length > limit,
    };
  },
};
Object.assign(window, {
  isTauri: true,
  __TAURI_INTERNALS__: {
    invoke: async (_: string, args: { call?: Call }) => {
      const answer = args.call && answers[args.call.method];
      if (!args.call || !answer) return null;
      asked.push(args.call.method);
      return answer(args.call.params);
    },
  },
});
const { Sessions, SessionView } = await import("./Sessions");
const { SidebarProvider } = await import("../../components/ui/sidebar");

const thread = (id: string, rest: object = {}) => ({
  id,
  machine: "here",
  native_id: `n-${id}`,
  title: `Thread ${id}`,
  tool: "codex",
  state: "working",
  ...rest,
});

let hidden = false;
Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
function show(next: boolean) {
  hidden = !next;
  document.dispatchEvent(new Event("visibilitychange"));
}
/** Hides and shows the window, which asks again without waiting for the next time. */
const again = () => {
  show(false);
  show(true);
};

afterEach(() => {
  hidden = false;
  asked = [];
});

it("lists the threads at work that are not in the list below", async () => {
  threads = [
    thread("a"),
    thread("b", { state: "idle" }),
    thread("c", { native_id: "native" }),
    thread("d", { is_subagent: true }),
    thread("e", { machine: "away" }),
    thread("f", { native_id: "n-a" }),
  ];
  await using _ = await render(
    <SidebarProvider>
      <Sessions query="" />
    </SidebarProvider>,
    { router: "/" },
  );
  await expect.element(page.getByRole("button", { name: /Thread a/ })).toBeVisible();
  expect(page.getByRole("button", { name: /Thread/ }).elements()).toHaveLength(1);
  threads = [thread("a", { title: "Renamed" })];
  again();
  await expect.element(page.getByRole("button", { name: /Renamed/ })).toBeVisible();
});

it("rests while the window is hidden, and asks at once when it shows", async () => {
  lines = [{ kind: "user", seq: 0, text: "Hello" }];
  await using _ = await render(
    <SidebarProvider>
      <SessionView session="s" machine="here" />
    </SidebarProvider>,
    { router: "/" },
  );
  await expect.element(page.getByText("Hello")).toBeVisible();
  show(false);
  asked = [];
  lines = [...lines, { kind: "text", seq: 1, text: "Hi" }];
  await new Promise((resolve) => setTimeout(resolve, 3000));
  expect(asked).toEqual([]);
  show(true);
  await expect.element(page.getByText("Hi")).toBeVisible();
});

it("keeps the messages on the page when older ones drop out", async () => {
  lines = Array.from({ length: 150 }, (_, seq) => ({ kind: "text", seq, text: `Line ${seq}.` }));
  await using _ = await render(
    <SidebarProvider>
      <SessionView session="s" machine="here" />
    </SidebarProvider>,
    { router: "/" },
  );
  const line = page.getByText("Line 149.");
  await expect.element(line).toBeVisible();
  const before = line.element();
  lines = [...lines, { kind: "text", seq: 150, text: "Line 150." }];
  again();
  await expect.element(page.getByText("Line 150.")).toBeVisible();
  expect(page.getByText("Line 50.").elements()).toHaveLength(0);
  expect(line.element()).toBe(before);
  await page.getByRole("button", { name: "Load earlier messages" }).click();
  again();
  await expect.element(page.getByText("Line 0.")).toBeInTheDocument();
});
