import "../index.css";
import { LivePeerId, ThreadId, type LiveServerMessage } from "@t3tools/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { boardImage, Whiteboard } from "./Whiteboard";

const self = LivePeerId.make("me");
const thread = ThreadId.make("meeting");
const point = { x: 280, y: 50 };
const stroke = { author: self, ink: "Blue", points: [point] } as const;

it("exports ink at twice the drawing resolution with an opaque white background", async () => {
  const image = await createImageBitmap(await boardImage([stroke]));
  try {
    expect([image.width, image.height]).toEqual([2000, 1250]);
    const ctx = document.createElement("canvas").getContext("2d")!;
    ctx.drawImage(image, -550, -90);
    expect([...ctx.getImageData(10, 10, 1, 1).data]).toEqual([37, 99, 235, 255]);
    expect([...ctx.getImageData(25, 25, 1, 1).data]).toEqual([255, 255, 255, 255]);
  } finally {
    image.close();
  }
});

it("syncs on open, shows an optimistic undo and waits for confirmation before clearing", async () => {
  const send = vi.fn();
  let receive!: (message: LiveServerMessage) => void;
  const session = {
    send,
    subscribe(listener: typeof receive) {
      receive = listener;
      return () => {};
    },
  };
  await using _ = await render(
    <Whiteboard session={session} ready visible connected peers={[]} close={() => {}} />,
  );
  expect(send).toHaveBeenCalledWith({ type: "boardSync" });
  receive({
    type: "boardSync", self, thread,
    strokes: [stroke, { ...stroke, author: LivePeerId.make("you") }],
  });
  const undo = page.getByRole("button", { name: "Undo mine" });
  await userEvent.click(undo);
  await expect.element(undo).toBeDisabled();
  expect(send).toHaveBeenLastCalledWith({ type: "board", edit: { tool: "undo" } });
  await userEvent.click(page.getByRole("button", { name: "Clear", exact: true }));
  expect(send).not.toHaveBeenCalledWith({ type: "board", edit: { tool: "clear" } });
  await userEvent.click(page.getByRole("button", { name: "Clear for everyone?" }));
  expect(send).toHaveBeenLastCalledWith({ type: "board", edit: { tool: "clear" } });
  await expect.element(page.getByRole("button", { name: "Save PNG" })).not.toBeInTheDocument();
});
