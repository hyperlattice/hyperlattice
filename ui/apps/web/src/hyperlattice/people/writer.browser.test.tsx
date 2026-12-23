import "../../index.css";

import { EnvironmentId } from "@t3tools/contracts";
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { UserMessageRow } from "../../components/chat/TimelineUserMessageRow";
import { TimelineRowCtx } from "../../components/chat/timelineRowContext";
import { install, reset, world } from "./testWorld";

vi.mock("../../state/environments", async (original) => ({
  ...(await original<object>()),
  useEnvironment: (id: string) =>
    world.environments.find(({ environmentId }) => environmentId === id) ?? null,
}));

beforeEach(() => {
  install();
  reset();
});

const show = (environment: string, context?: object) =>
  render(
    <TimelineRowCtx
      value={
        {
          activeThreadEnvironmentId: EnvironmentId.make(environment),
          workflowOpening: null,
          runs: [],
          skills: [],
          timestampFormat: "locale",
          resolvedTheme: "light",
          canOperateThread: false,
          retryableWorkspacePreparationRunIds: new Set(),
        } as never
      }
    >
      <UserMessageRow
        row={
          {
            kind: "message",
            id: "row",
            message: {
              id: "message",
              role: "user",
              text: "Fix the login",
              createdBy: "user",
              createdAt: "2026-12-22T10:00:00.000Z",
              ...(context && { context }),
            },
          } as never
        }
      />
    </TimelineRowCtx>,
  );

it("names the linked person who wrote a message, and not you", async () => {
  await using mine = await show("here");
  await expect.element(page.getByText("Fix the login")).toBeVisible();
  expect(mine.getByTitle(/./).elements()).toHaveLength(0);
  await using _ = await show("here", { version: 1, records: [], sender: { name: "Ada" } });
  await expect.element(page.getByTitle("Ada")).toBeVisible();
});

it("names the owner in a thread on their device", async () => {
  await using _ = await show("sam-mac");
  await expect.element(page.getByTitle("Sam Okafor")).toBeVisible();
});
