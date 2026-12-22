import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vite-plus/test";
import { commands, userEvent } from "vite-plus/test/browser";

import titlebar from "../../../../../../apps/desktop/src-tauri/src/titlebar.js?raw";

const invoke = vi.fn(async (_command: string, _args: { action: string }) => ({
  maximized: false,
  fullscreen: false,
}));
const page = document.createElement("div");

const sent = () => invoke.mock.calls.map(([, { action }]) => action);
const pressed = async (selector: string, press = userEvent.click) => {
  await press(page.querySelector(selector)!);
  return sent();
};
const button = (action: string) =>
  document
    .getElementById("window-controls")!
    .shadowRoot!.querySelector<HTMLButtonElement>(`[data-action=${action}]`)!;

beforeAll(() => {
  // The app injects the script before the page, once for each document.
  Object.assign(window, { __TAURI_INTERNALS__: { invoke } });
  new Function(titlebar)();
});

beforeEach(() => {
  page.innerHTML = `
    <header class="drag-region" style="position:fixed;top:60px;left:0;width:300px;height:40px">
      <span id="title">Thread</span><button id="inside"><i id="icon">x</i></button>
      <input id="field" /><b id="tab" class="[-webkit-app-region:no-drag]">Tab</b>
    </header>
    <p id="strip" style="position:fixed;top:0;left:0;margin:0">A page without a header</p>
    <p id="body" style="position:fixed;top:120px;left:0;margin:0">Text</p>`;
  document.body.append(page);
  invoke.mockClear();
});

afterEach(() => page.remove());

it("moves the window by a header, and by the top of a page that has none", async () => {
  expect(await pressed("#title")).toEqual(["drag"]);
  expect(await pressed("#strip")).toEqual(["drag", "drag"]);
});

it("maximizes on a double click", async () => {
  expect(await pressed("#title", userEvent.dblClick)).toEqual(["drag", "toggle_maximize"]);
});

it("leaves controls, claimed areas and the rest of the page alone", async () => {
  for (const selector of ["#icon", "#field", "#tab", "#body"]) await pressed(selector);
  await userEvent.click(page.querySelector("#title")!, { button: "right" });
  expect(sent()).toEqual([]);
});

it("does not move the window when the page handled the press", async () => {
  page.querySelector("#title")!.addEventListener("mousedown", (event) => event.preventDefault());
  expect(await pressed("#title")).toEqual([]);
});

it("works its buttons over a dialog without telling the page", async () => {
  const seen = vi.fn();
  document.addEventListener("pointerdown", seen, true);
  page.inert = true;
  for (const action of ["minimize", "toggle_maximize", "close"]) {
    await userEvent.click(button(action));
  }
  document.removeEventListener("pointerdown", seen, true);
  page.inert = false;
  expect(sent()).toEqual(["minimize", "toggle_maximize", "close"]);
  expect(seen).not.toHaveBeenCalled();
});

it("follows the window's real state", async () => {
  const resized = async (state: { maximized: boolean; fullscreen: boolean }) => {
    invoke.mockResolvedValueOnce(state);
    window.dispatchEvent(new Event("resize"));
  };
  await resized({ maximized: true, fullscreen: false });
  await expect.poll(() => button("toggle_maximize").ariaLabel).toBe("Restore");
  await resized({ maximized: false, fullscreen: false });
  await expect.poll(() => button("toggle_maximize").ariaLabel).toBe("Maximize");
  await resized({ maximized: false, fullscreen: true });
  await expect.poll(() => button("close").checkVisibility()).toBe(false);
  expect(document.documentElement.hasAttribute("data-window-fullscreen")).toBe(true);
  await resized({ maximized: false, fullscreen: false });
  await expect.poll(() => button("close").checkVisibility()).toBe(true);
  await commands.resetPointer();
});
