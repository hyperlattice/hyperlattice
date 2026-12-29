import "../../index.css";
import { useRef, useState } from "react";
import { page, userEvent } from "vite-plus/test/browser";
import { beforeEach, expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { registerLiveTimeline } from "../pointerTimeline";

const MINUTE = 60_000;
const mocks = vi.hoisted(() => ({
  host: null as string | null,
  connected: true,
  messages: [] as object[],
  changed: () => {},
  runs: [] as object[],
  shell: {} as Record<string, unknown>,
  files: null as string[] | null,
  reads: [] as unknown[][],
}));

vi.mock("../../state/entities", async (original) => {
  const { useSyncExternalStore } = await import("react");
  return {
    ...(await original<object>()),
    readThreadShell: () => mocks.shell,
    useQuietThreadShell: () => mocks.shell,
    useQuietThreadProjection: () => {
      const messages = useSyncExternalStore(
        (listener) => {
          mocks.changed = listener;
          return () => {};
        },
        () => mocks.messages,
      );
      return { projection: { messages, runs: mocks.runs, runtimeRequests: [] } };
    },
    useThreadHistory: () => ({ hasMoreHistory: false }),
  };
});
vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironmentConnected: () => mocks.connected,
}));
vi.mock("../links", async (original) => ({
  ...(await original<object>()),
  useLinks: () => ({ links: { person: { id: "roy", name: "Roy" }, devices: [] } }),
}));
vi.mock("../people-state", () => ({ useHost: () => mocks.host }));
vi.mock("./read", () => ({
  changedSince: async (...asked: unknown[]) => {
    mocks.reads.push(asked);
    return mocks.files;
  },
  loadAround: async () => {},
}));
const { CatchUp } = await import("./CatchUp");
const { saveVisit } = await import("./visits");

const time = (minutes: number) => ({ epochMilliseconds: Date.now() - minutes * MINUTE });
const message = (id: string, minutes: number, name: string | null, rest: object = {}) => ({
  id,
  role: "user",
  text: `Text of ${id}`,
  createdBy: "user",
  runId: null,
  createdAt: time(minutes),
  ...(name && { context: { version: 1, records: [], sender: { name } } }),
  ...rest,
});
const says = (text: string) =>
  expect.poll(() => document.querySelector("[data-testid=lane]")?.textContent).toContain(text);
const left = (minutes: number) =>
  saveVisit("here:t", Date.now() - minutes * MINUTE, Date.now() - minutes * MINUTE);

function Chat() {
  const root = useRef<HTMLDivElement>(null);
  const [lane, setLane] = useState<HTMLElement | null>(null);
  return (
    <div ref={root} data-chat-column>
      <main style={{ height: 200, overflowY: "auto" }}>
        {Array.from({ length: 40 }, (_, n) => (
          <div key={n} data-timeline-row-id={`m${n}`} style={{ height: 60 }}>
            message {n}
          </div>
        ))}
      </main>
      <div ref={setLane} data-testid="lane" />
      <CatchUp environment={"here" as never} thread={"t" as never} root={root} lane={lane} />
    </div>
  );
}

beforeEach(() => {
  localStorage.clear();
  mocks.host = null;
  mocks.connected = true;
  mocks.reads.length = 0;
  mocks.files = ["src/a.ts", "src/b.ts", "src/c.ts", "src/d.ts", "src/e.ts"];
  mocks.runs = [
    { status: "completed", completedAt: time(60) },
    { status: "completed", completedAt: time(50) },
    { status: "failed", completedAt: time(40) },
  ];
  mocks.messages = [message("m0", 300, null), message("m20", 70, "Ana"), message("m25", 65, "Sam")];
  mocks.shell = {
    updatedAt: new Date(Date.now() - 40 * MINUTE).toISOString(),
    hasPendingApprovals: true,
    latestRun: null,
    runtime: null,
  };
});

it("sums up what you missed, and goes to where you left off", async () => {
  left(120);
  await using _ = await render(<Chat />);
  const strip = page.getByRole("region", { name: "Since you were here" });
  await says("Since you were here, 2h ago");
  await says(
    "Ana, Sam wrote · 2 turns finished · 1 turn failed · Changed a.ts, b.ts, c.ts +2 · Waiting for an approval",
  );
  expect(mocks.reads).toHaveLength(1);

  const scroll = document.querySelector("main")!;
  const detach = registerLiveTimeline(
    { scrollNode: scroll, navigate: () => {} } as never,
    {
      getState: () => ({
        indexByKey: (key: string) =>
          scroll.querySelector(`[data-timeline-row-id="${key}"]`) ? 1 : undefined,
      }),
      scrollToOffset: async ({ offset }: { offset: number }) => void (scroll.scrollTop = offset),
    } as never,
  );
  await userEvent.click(page.getByRole("button", { name: "Jump to where you left off" }));
  await expect.element(strip).not.toBeInTheDocument();
  expect(scroll.scrollTop).toBe(20 * 60 - 18);
  detach?.();
});

it("stays, and says so, if it can't show the place", async () => {
  left(120);
  await using _ = await render(<Chat />);
  await userEvent.click(page.getByRole("button", { name: "Jump to where you left off" }));
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("That part of the thread can't be shown right now.");
  await userEvent.click(page.getByRole("button", { name: "Dismiss" }));
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
});

it("introduces someone else's thread the first time only", async () => {
  mocks.host = "Ana";
  mocks.files = null;
  mocks.connected = false;
  {
    await using _ = await render(<Chat />);
    await says("Started by Ana");
    await says("First asked: Text of m0");
    await says("Its device is offline");
    expect(mocks.reads).toHaveLength(0);
  }
  await using _ = await render(<Chat />);
  await expect.element(page.getByText("message 0")).toBeInTheDocument();
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
});

it("goes away when you send something", async () => {
  left(120);
  await using _ = await render(<Chat />);
  await says("Since you were here");
  mocks.messages = [...mocks.messages, message("m30", 0, null)];
  mocks.changed();
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
});

it("shows nothing after a short break, or if only you wrote", async () => {
  left(5);
  mocks.messages = [message("m20", 2, "Ana")];
  {
    await using _ = await render(<Chat />);
    await expect.element(page.getByText("message 0")).toBeInTheDocument();
    await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
  }
  left(120);
  mocks.runs = [];
  mocks.messages = [message("m20", 60, null)];
  await using _ = await render(<Chat />);
  await expect.element(page.getByText("message 0")).toBeInTheDocument();
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
  expect(mocks.reads).toHaveLength(0);
});
