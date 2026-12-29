import { expect, it, vi } from "vite-plus/test";

import { whileShown } from "./whileShown";

it("defers hidden work, avoids overlapping reads and stays stopped after cleanup", async () => {
  const doc = Object.assign(new EventTarget(), { hidden: true });
  const show = (hidden: boolean) => {
    doc.hidden = hidden;
    doc.dispatchEvent(new Event("visibilitychange"));
  };
  const pending = Promise.withResolvers<void>();
  const read = vi.fn(() => pending.promise);
  vi.useFakeTimers();
  try {
    const stop = whileShown(read, 100, doc as Document);
    await vi.advanceTimersByTimeAsync(200);
    expect(read).not.toHaveBeenCalled();
    show(false);
    show(true);
    show(false);
    expect(read).toHaveBeenCalledTimes(1);
    stop();
    pending.resolve();
    show(false);
    await vi.advanceTimersByTimeAsync(200);
    expect(read).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});
