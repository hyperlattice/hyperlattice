import type { EnvironmentId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import type { DeviceId, LinkedDevice, Links } from "../links";
import {
  blockedBy,
  type Copy,
  movedNote,
  offered,
  type Owner,
  ownerOf,
  type Place,
  sourcesFor,
  takenBack,
} from "./sources";

const env = (id: string) => id as EnvironmentId;
const sam: Owner = { kind: "other", id: "sam", name: "Sam", guest: true };
const claude = { id: "claudeAgent", name: "Claude" };
const codex = { id: "codex", name: "Codex" };

const mine: Copy = {
  environment: env("mine"),
  device: "Roy's PC",
  owner: { kind: "you" },
  here: true,
  online: true,
  agents: [claude],
};
const sams: Copy = {
  environment: env("sams"),
  device: "Sam's MacBook",
  owner: sam,
  here: false,
  online: true,
  agents: [claude, codex],
};
const see = (over: Partial<Parameters<typeof sourcesFor>[0]>) =>
  sourcesFor({
    you: "Roy",
    copies: [mine, sams],
    current: mine.environment,
    movable: true,
    cloneTargets: [],
    hasAddress: true,
    ...over,
  });
const labels = (sources: ReturnType<typeof see>) => sources?.choices.map(({ label }) => label);

describe("whose device it is", () => {
  const link: LinkedDevice = {
    id: "d" as DeviceId,
    person: { id: "sam", name: "Sam" },
    name: "MacBook",
    gives: "none",
    gets: "guest",
    ai: [],
    shares: {},
    online: true,
    origin: "http://localhost:47431",
  };
  const links: Links = {
    person: { id: "roy", name: "Roy" },
    name: "PC",
    paused: false,
    devices: [link],
    invites: [],
  };
  it("is yours only if you gave it everything", () => {
    const claims = { ...link, person: links.person };
    expect(ownerOf(links, true, { ...claims, gives: "owner" })).toEqual({ kind: "you" });
    expect(ownerOf(links, true, claims).kind).toBe("other");
  });
  it("is unknown for a linked device without a link", () => {
    expect(ownerOf(null, true, undefined)).toEqual({ kind: "unknown" });
    expect(ownerOf(links, true, { ...link, gets: "none" })).toEqual({ kind: "unknown" });
    expect(ownerOf(null, false, undefined)).toEqual({ kind: "you" });
  });
});

describe("sources for a new thread", () => {
  it("adds nothing while only your own AI is involved", () => {
    expect(see({ copies: [mine] })).toBeNull();
    expect(see({ copies: [mine, { ...sams, agents: [] }] })).toBeNull();
    expect(see({ copies: [mine, { ...sams, agents: null }] })).toBeNull();
    expect(see({ copies: [mine, { ...sams, online: false }] })).toBeNull();
  });
  it("offers yours and Sam's, and says which is chosen", () => {
    const yours = see({});
    expect(labels(yours)).toEqual(["Your usage", "Sam's usage"]);
    expect(yours?.lender).toBeNull();
    const theirs = see({ current: sams.environment });
    expect(theirs?.lender).toEqual({ id: "sam", name: "Sam", guest: true });
    expect(theirs?.choices.map(({ selected }) => selected)).toEqual([false, true]);
  });
  it("offers one choice per person, on a device that is online", () => {
    const desktop = { ...sams, environment: env("desktop"), device: "Sam's PC" };
    const sources = see({ copies: [mine, { ...sams, online: false }, desktop] });
    expect(sources?.choices.map(({ environment }) => environment)).toEqual(["mine", "desktop"]);
  });
  it("explains why your AI can't be chosen without a copy, and how to get one", () => {
    const alone = { copies: [sams], current: sams.environment };
    const clonable = see({ ...alone, cloneTargets: [env("mine")] });
    expect(clonable?.choices[0]).toMatchObject({ label: "Your usage", environment: null });
    expect(clonable?.missing?.cloneTo).toBe("mine");
    const noAddress = see({ ...alone, hasAddress: false, cloneTargets: [env("mine")] });
    expect(noAddress?.missing).toMatchObject({ cloneTo: null });
    expect(noAddress?.missing?.reason).toContain("no repository address");
  });
  it("offers only your own AI once Sam takes everything back", () => {
    const sources = see({
      copies: [mine, { ...sams, agents: [] }],
      current: sams.environment,
    });
    expect(labels(sources)).toEqual(["Your usage"]);
    expect(blockedBy(sources)).toBe("Sam hasn't shared any AI with you.");
  });
});

it("a thread that has started names the lender and offers no move", () => {
  const sources = see({ current: sams.environment, movable: false });
  expect(sources?.choices).toEqual([]);
  expect(sources?.lender?.name).toBe("Sam");
  expect(sources?.own).toBe("mine");
  expect(see({ movable: false })).toBeNull();
});

it("sends nothing while it is not known whose AI would answer", () => {
  const lost: Copy = { ...sams, owner: { kind: "unknown" } };
  expect(blockedBy(see({ copies: [mine, lost], current: lost.environment }))).not.toBeNull();
  expect(blockedBy(see({ current: sams.environment }))).toBeNull();
  expect(blockedBy(null)).toBeNull();
});

it("an owner's own device is never watch-only", () => {
  const owned: Copy = { ...sams, owner: { ...sam, guest: false } as Owner, agents: [] };
  expect(see({ copies: [owned], current: owned.environment })?.watching).toBe(false);
});

it("leaves out other people's devices where nothing may run, except the current one", () => {
  const none = { ...sams, agents: [] };
  expect(offered([mine, none], mine.environment)).toEqual([mine]);
  expect(offered([mine, none], none.environment)).toEqual([mine, none]);
});

it("says so when the chosen agent is taken back", () => {
  const before = { agents: [claude, codex], chosen: "claudeAgent" };
  expect(takenBack("Sam", before, { agents: [codex], chosen: "codex" })).toEqual({
    title: "Sam no longer shares Claude with you",
    description: "This thread now uses Sam's Codex, unless you choose something else.",
  });
  expect(takenBack("Sam", before, { agents: [], chosen: null })?.description).toContain(
    "Nothing more is sent",
  );
  expect(takenBack("Sam", before, { agents: [claude], chosen: "claudeAgent" })).toBeNull();
});

it("names what a draft leaves behind when it changes hands", () => {
  const place = (over: Partial<Place>): Place => ({
    owner: { kind: "you" },
    worktree: null,
    base: null,
    pullRequest: false,
    attachments: 0,
    ...over,
  });
  const moved = movedNote(
    place({ worktree: "/w/fix", attachments: 2 }),
    place({ owner: sam, attachments: 2 }),
  );
  expect(moved?.title).toBe("This thread now uses Sam's AI");
  expect(moved?.description).toContain("worktree you picked stays behind");
  expect(moved?.description).toContain("2 attachments are copied to Sam's device");
  expect(
    movedNote(place({ base: "fix" }), place({ owner: sam, base: "main" }))?.description,
  ).toContain("no branch fix");
  expect(movedNote(place({}), place({ owner: sam }))).toBeNull();
  expect(movedNote(place({ worktree: "/w/fix" }), place({}))).toBeNull();
  expect(movedNote(place({ owner: sam }), place({}), true)).toEqual({
    title: "Sam's device is no longer linked",
    description: "This thread now uses your own AI.",
  });
});
