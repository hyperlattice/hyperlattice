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
  watching: false,
  runs: [] as object[],
  shell: {} as Record<string, unknown>,
  hasMoreHistory: false,
  loadAround: async () => true,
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
          mocks.watching = true;
          return () => {
            mocks.watching = false;
          };
        },
        () => mocks.messages,
      );
      return { projection: { messages, runs: mocks.runs, runtimeRequests: [] } };
    },
    useThreadHistory: () => ({ hasMoreHistory: mocks.hasMoreHistory }),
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
    return mocks.files && { paths: mocks.files, count: mocks.files.length };
  },
  loadAround: () => mocks.loadAround(),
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
const summarySays = (text: string) =>
  expect.poll(() => document.querySelector<HTMLElement>('[role="dialog"]')?.innerText).toContain(text);
const left = (minutes: number) =>
  saveVisit("here:t", Date.now() - minutes * MINUTE, Date.now() - minutes * MINUTE);

/** Makes the chat's rows a timeline. It has none of them while `here` says no. */
function timeline(here = () => true) {
  const scroll = document.querySelector("main")!;
  const detach = registerLiveTimeline(
    { scrollNode: scroll, navigate: () => {} } as never,
    {
      getState: () => ({
        indexByKey: (key: string) =>
          here() && scroll.querySelector(`[data-timeline-row-id="${key}"]`) ? 1 : undefined,
      }),
      scrollToOffset: async ({ offset }: { offset: number }) => void (scroll.scrollTop = offset),
    } as never,
  );
  return { scroll, detach };
}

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
  mocks.hasMoreHistory = false;
  mocks.loadAround = async () => true;
  mocks.reads.length = 0;
  mocks.files = ["src/a.ts", "src/b.ts", "src/c.ts", "src/d.ts", "src/e.ts"];
  mocks.runs = [
    { ordinal: 1, status: "completed", completedAt: time(60) },
    { ordinal: 2, status: "completed", completedAt: time(50) },
    { ordinal: 3, status: "failed", completedAt: time(40) },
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

  const { scroll, detach } = timeline();
  await userEvent.click(page.getByRole("button", { name: "Jump to where you left off" }));
  await expect.element(strip).not.toBeInTheDocument();
  expect(scroll.scrollTop).toBe(20 * 60 - 18);
  detach?.();
});

it("does not move the timeline any more if you dismiss it while an older part loads", async () => {
  left(120);
  const load = Promise.withResolvers<boolean>();
  mocks.hasMoreHistory = true;
  mocks.loadAround = () => load.promise;
  await using _ = await render(<Chat />);
  let here = false;
  const { scroll, detach } = timeline(() => here);
  await userEvent.click(page.getByRole("button", { name: "Jump to where you left off" }));
  await expect.element(page.getByRole("status", { name: "Loading" })).toBeInTheDocument();
  await userEvent.click(page.getByRole("button", { name: "Dismiss" }));
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
  here = true;
  load.resolve(true);
  await new Promise((later) => setTimeout(later, 100));
  expect(scroll.scrollTop).toBe(0);
  detach?.();
});

it("does not guess how a long thread began, or how many turns it had", async () => {
  mocks.host = "Ana";
  mocks.hasMoreHistory = true;
  mocks.runs = mocks.runs.slice(1);
  await using _ = await render(<Chat />);
  await says("At least 1 turn finished · At least 1 turn failed");
  const lane = document.querySelector("[data-testid=lane]")!;
  expect(lane.textContent).toContain("New to this thread");
  expect(lane.textContent).not.toContain("Started by");
  expect(lane.textContent).not.toContain("First asked");
});

it("says if the files can't be read, and asks only if a turn ended", async () => {
  left(120);
  mocks.files = null;
  {
    await using _ = await render(<Chat />);
    await says("1 turn failed · Couldn't read which files changed · Waiting for an approval");
    expect(mocks.reads).toHaveLength(1);
  }
  localStorage.clear();
  left(120);
  mocks.runs = [];
  await using _ = await render(<Chat />);
  await says("Ana, Sam wrote · Waiting for an approval");
  expect(mocks.reads).toHaveLength(1);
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
  await expect
    .element(page.getByRole("region", { name: "New to this thread" }))
    .not.toBeInTheDocument();
  await userEvent.click(page.getByRole("button", { name: "Summary & save" }));
  await expect.element(page.getByRole("dialog")).toBeVisible();
  await summarySays("Latest request — Sam: Text of m25");
});

it("explains missing history and disables empty downloads", async () => {
  mocks.host = "Ana";
  mocks.hasMoreHistory = true;
  mocks.messages = [];
  await using _ = await render(<Chat />);
  await userEvent.click(page.getByRole("button", { name: "Summary & save" }));
  await expect.element(page.getByRole("dialog")).toBeVisible();
  await summarySays("Partial history");
  await summarySays("No finished conversation text");
  await expect.element(page.getByRole("button", { name: "Save summary" })).toBeDisabled();
  await expect
    .element(page.getByRole("button", { name: "Save loaded conversation" }))
    .toBeDisabled();
});

it("goes away when you send something", async () => {
  left(120);
  await using _ = await render(<Chat />);
  await says("Since you were here");
  mocks.messages = [...mocks.messages, message("m30", 0, null)];
  mocks.changed();
  await expect.element(page.getByTestId("lane")).toBeEmptyDOMElement();
});

it("stays if more history brings an older message of yours", async () => {
  left(120);
  mocks.messages = [message("m20", 70, "Ana")];
  await using _ = await render(<Chat />);
  await says("Ana wrote");
  mocks.messages = [message("m0", 300, null), message("m20", 70, "Ana"), message("m25", 65, "Sam")];
  mocks.changed();
  await says("Ana, Sam wrote");
});

it("stops watching the thread once it is sure that you missed nothing", async () => {
  left(120);
  mocks.runs = [];
  mocks.messages = [message("m20", 60, null)];
  await using _ = await render(<Chat />);
  await expect.poll(() => mocks.watching).toBe(true);
  mocks.messages = [...mocks.messages, message("m30", -1, null, { role: "assistant" })];
  mocks.changed();
  await expect.poll(() => mocks.watching).toBe(false);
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
