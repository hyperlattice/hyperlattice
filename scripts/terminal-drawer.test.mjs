import assert from "node:assert/strict";
import { test } from "node:test";
import {
  compactTerminal,
  terminalResizeKey,
} from "../ui/apps/web/src/hyperlattice/drawerLayout.ts";

test("a narrow drawer or right panel uses one pane at a time", () => {
  assert.equal(compactTerminal(320), true);
  assert.equal(compactTerminal(559), true);
  assert.equal(compactTerminal(560), false);
  assert.equal(compactTerminal(1200), false);
});

test("keyboard resize grows upward, respects bounds and leaves other keys alone", () => {
  assert.equal(terminalResizeKey("ArrowUp", 240, 400), 272);
  assert.equal(terminalResizeKey("ArrowDown", 240, 400), 208);
  assert.equal(terminalResizeKey("ArrowUp", 395, 400), 400);
  assert.equal(terminalResizeKey("ArrowDown", 195, 400), 180);
  assert.equal(terminalResizeKey("Home", 240, 400), 180);
  assert.equal(terminalResizeKey("End", 240, 400), 400);
  assert.equal(terminalResizeKey("Tab", 240, 400), null);
});

test("the composer can leave less than the normal minimum available", () => {
  for (const key of ["ArrowUp", "ArrowDown", "Home", "End"]) {
    assert.equal(terminalResizeKey(key, 110, 110), 110);
  }
});
