import { afterEach, expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { calls, install, reset, world } from "./testWorld";

install();
const { readLinks } = await import("../links");
const { Avatar } = await import("./Avatar");
const { PicturePicker } = await import("./PicturePicker");

const Ana = () => <Avatar person="person-Ana" name="Ana" />;
const poll = () => document.dispatchEvent(new Event("visibilitychange"));
const asked = () => calls.filter(({ method }) => method === "picture").length;

function drawn(width: number, height: number, color: string) {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d")!;
  context.fillStyle = color;
  context.fillRect(0, 0, width, height);
  return canvas;
}

afterEach(() => vi.restoreAllMocks());

it("only asks for mounted people's pictures and shares a picture across people", async () => {
  const red = drawn(8, 8, "red").toDataURL();
  const blue = drawn(8, 8, "blue").toDataURL();
  reset(({ links, pictures }) => {
    links.pictures = { "person-Ana": "shared", "person-Lee": "shared", "person-Ivo": "ivo" };
    pictures.set("shared", red);
    pictures.set("ivo", blue);
  });
  await using screen = await render(
    <div>
      <Ana />
      <Avatar person="person-Lee" name="Lee" />
    </div>,
  );
  const images = () => [...screen.container.querySelectorAll("img")].map(({ src }) => src);
  await vi.waitFor(() => expect(images()).toEqual([red, red]));
  expect(asked()).toBe(1);
  await screen.rerender(<Avatar person="person-Ivo" name="Ivo" />);
  await vi.waitFor(() => expect(images()).toEqual([blue]));
  expect(asked()).toBe(2);
});

it("asks again for a picture that was not there, then shows it at once wherever it appears", async () => {
  reset(({ links }) => {
    links.pictures = { "person-Ana": "late" };
  });
  await using screen = await render(<Ana />);
  await vi.waitFor(() => expect(asked()).toBe(1));
  expect(screen.container.querySelector("text")?.textContent).toBe("A");
  const links = readLinks();
  world.pictures.set("late", drawn(8, 8, "red").toDataURL());
  poll();
  await vi.waitFor(() => expect(screen.container.querySelector("img")).not.toBeNull());
  expect(asked()).toBe(2);
  // Nothing else changed, so nobody has to look at the links again.
  expect(readLinks()).toBe(links);
  await screen.rerender(
    <div>
      <Ana />
      <Ana />
    </div>,
  );
  expect(screen.container.querySelectorAll("img")).toHaveLength(2);
  expect(asked()).toBe(2);
});

it("goes back to the initial everywhere when a picture is broken", async () => {
  const blue = drawn(8, 8, "blue").toDataURL();
  reset(({ links, pictures }) => {
    links.pictures = { "person-Ana": "broken" };
    pictures.set("broken", blue);
  });
  await using screen = await render(
    <div>
      <Ana />
      <Ana />
    </div>,
  );
  const images = () => [...screen.container.querySelectorAll("img")];
  await vi.waitFor(() => expect(images().map(({ src }) => src)).toEqual([blue, blue]));
  images()[0]!.dispatchEvent(new Event("error"));
  await vi.waitFor(() => expect(screen.container.querySelectorAll("svg")).toHaveLength(2));
  expect(asked()).toBe(1);
});

it("makes a JPEG where WebP can't be written, unless the picture is transparent", async () => {
  reset();
  const { toDataURL } = HTMLCanvasElement.prototype;
  vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockImplementation(function (
    this: HTMLCanvasElement,
    type,
    quality,
  ) {
    return toDataURL.call(this, type === "image/webp" ? "image/png" : type, quality);
  });
  await using screen = await render(<PicturePicker />);
  const input = screen.container.querySelector("input")!;
  // What the Base64 of a JPEG and of a PNG starts with.
  for (const [color, start] of [
    ["rgb(200 40 40)", "/9j/"],
    ["rgb(200 40 40 / 0.5)", "iVBOR"],
  ] as const) {
    calls.length = 0;
    const file = await new Promise<Blob>((resolve) =>
      drawn(300, 500, color).toBlob((blob) => resolve(blob!)),
    );
    const transfer = new DataTransfer();
    transfer.items.add(new File([file], "me.png", { type: "image/png" }));
    input.files = transfer.files;
    input.dispatchEvent(new Event("change", { bubbles: true }));
    await vi.waitFor(() => {
      const sent = calls.find(({ method }) => method === "set_picture");
      expect(String(sent?.params?.picture).slice(0, start.length)).toBe(start);
    });
  }
});
