import { expect, it } from "vite-plus/test";

import type { DeviceId } from "../links";
import { type Person, peopleIn } from "../people-state";
import { blocked, deviceMenu, type Entry, personMenu, toChoice, toItems } from "./menus";
import {
  onlyShown,
  othersThan,
  ownAgents,
  sayInvite,
  sayReach,
  theyCanUse,
  youCanUse,
} from "./sharing";
import { primary, provider, reset, world } from "./testWorld";

const everyone = () => peopleIn({ ...world, primary, problems: new Map<DeviceId, string>() });
const find = (name: string) => {
  const person = everyone().find((candidate) => candidate.name.startsWith(name));
  if (!person) throw new Error(`nobody is called ${name}`);
  return person;
};
const menuOf = (person: Person, only = false) =>
  personMenu(person, { projects: world.projects as never, paused: false, only, canFilter: true });
const labels = (entries: readonly Entry[]) => entries.map(({ label }) => label);
const mine = () => ownAgents(world.providers.get(primary) ?? []);
const say = (person: Person) => [
  sayReach(youCanUse(person), "you"),
  sayReach(theyCanUse(person, mine()), "they"),
];

it("lists you first, then who is online, then the others", () => {
  reset();
  expect(everyone().map(({ name }) => name.split(" ")[0])).toEqual([
    "Roy",
    "Ana",
    "Lee",
    "Maximiliana",
    "Sam",
    "Ivo",
  ]);
});

it("keeps working threads in order on the first environment for each device", () => {
  reset((next) => {
    next.environments.push({
      ...next.environments[1]!,
      environmentId: "duplicate" as never,
      displayUrl: "http://localhost:47431/also-sam",
    });
    next.threads.push({ ...next.threads[1]!, environmentId: primary, id: "other" as never });
  });
  const sam = find("Sam");
  expect(sam.devices.map(({ working }) => working.map(({ threadId }) => threadId))).toEqual([
    ["t2", "t3"],
    [],
  ]);
  expect(find("Roy").devices[0]?.working.map(({ threadId }) => threadId)).toEqual(["other"]);
});

it("tells in both directions whose AI may be used", () => {
  reset();
  expect(say(find("Sam"))).toEqual(["Claude, Codex", "Claude"]);
  expect(say(find("Ana"))).toEqual(["nothing, you only watch", "nothing on this computer"]);
  expect(say(find("Lee"))).toEqual(["nothing, you can't open their devices", "Codex"]);
  expect(say(find("Maximiliana"))).toEqual(["Codex", "nothing, they only watch"]);
  expect(say(find("Ivo"))[0]).toBe("not known right now");
});

it("does not call an agent usable once it can't run here", () => {
  reset((next) => {
    next.links.devices[0]!.ai = ["cursor", "claude_work", "gone"];
    next.links.devices[1]!.ai = [];
  });
  expect(say(find("Sam"))[1]).toBe("nothing, they only watch");
});

it("says what a link gives, also when an agent has no project to run in", () => {
  expect(sayInvite(["notes", "app"], true, ["Codex"])).toEqual([
    "They see all threads in notes and app.",
    "They can use Codex on your account.",
  ]);
  expect(sayInvite([], false, ["Codex"])).toEqual([
    "They see none of your threads yet.",
    "They can use Codex on your account, once you share a project.",
  ]);
  expect(sayInvite([], false, [])).toEqual([
    "They can message you. They see none of your threads and can't use your AI.",
  ]);
});

it("offers others only Claude and Codex, and says why not the rest", () => {
  reset();
  expect(mine().map(({ id, refusal }) => [id, refusal !== null])).toEqual([
    ["claudeAgent", false],
    ["codex", false],
    ["claude_work", true],
    ["cursor", true],
  ]);
  expect(ownAgents([provider("codex", "codex", { enabled: false })])).toEqual([]);
});

it("offers only what works for a person", () => {
  reset();
  expect(labels(menuOf(find("Sam")))).toEqual([
    "Message",
    "New thread in",
    "Show only their threads",
    "Ask for earlier threads",
    "Share projects…",
    "AI they can use…",
    "Copy name",
    "Disconnect…",
  ]);
  expect(menuOf(find("Ivo"))[1]).toMatchObject({ detail: "Offline", choice: null });
  expect(menuOf(find("Ana"))[1]).toMatchObject({ detail: "Watch only", choice: null });
  // She has no way in here, so there is no AI to choose for her.
  expect(labels(menuOf(find("Ana")))).not.toContain("AI they can use…");
  expect(labels(menuOf(find("Ana")))).toContain("Let them use this computer…");
  // You have no way in there.
  expect(labels(menuOf(find("Lee")))).not.toContain("New thread");
  expect(labels(menuOf(find("Roy")))).toEqual([
    "New thread in",
    "Show only your threads",
    "Edit your profile…",
    "Add a device…",
    "Pause sharing",
  ]);
  expect(labels(menuOf(find("Sam"), true))).toContain("Show everyone's threads");
});

it("starts a thread in the only project, or asks for the device and project", () => {
  reset();
  expect(menuOf(find("Maximiliana"))[1]).toMatchObject({
    label: "New thread",
    choice: { do: "start", project: { environmentId: "max", projectId: "m1" } },
  });
  reset((next) => {
    next.links.devices[1]!.online = true;
    next.environments.push({
      ...next.environments[1]!,
      environmentId: "sam-pc" as never,
      label: "Sam's desktop",
      displayUrl: "http://localhost:47432/",
    });
    next.projects.push({ ...next.projects[2]!, environmentId: "sam-pc", id: "d1" });
  });
  const start = menuOf(find("Sam"))[1]!;
  expect(start.label).toBe("New thread on");
  expect(start.entries!.map(({ label, entries }) => [label, labels(entries!)])).toEqual([
    ["Sam's MacBook Pro", ["field-guide", "hyperlattice"]],
    ["Sam's desktop", ["hyperlattice"]],
  ]);
});

it("offers no AI and no disconnecting for the computer you are at", () => {
  reset();
  const you = find("Roy");
  expect(labels(deviceMenu(you, you.devices[0]!, world.projects as never))).toEqual([
    "New thread in",
  ]);
  expect(blocked(find("Lee").devices[0]!, [])).toBe("You can't open it");
});

it("gives back the choice of a menu entry, and turns off entries without one", () => {
  const [on, off] = toItems([
    { label: "a", choice: { do: "show everyone" } },
    { label: "b", choice: null },
  ]);
  expect(toChoice(on!.id)).toEqual({ do: "show everyone" });
  expect([on!.disabled, off!.disabled]).toEqual([false, true]);
});

it("knows whose threads a filter shows", () => {
  reset();
  const people = everyone();
  const sam = find("Sam");
  const others = othersThan(sam, people)!;
  expect([...others].toSorted()).toEqual(["ana", "here", "ivo", "max"]);
  expect(onlyShown(people, others)?.name).toBe("Sam Okafor");
  expect(onlyShown(people, new Set())).toBeUndefined();
  // Nothing of Lee's could be shown.
  expect(othersThan(find("Lee"), people)).toBeNull();
});
