/**
 * Runs something now, and again `delay` after each time it is done. It rests while `doc` is
 * hidden, and runs at once when that shows again.
 */
export function whileShown(run: () => Promise<void>, delay: number, doc = document): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let busy = false;
  let stopped = false;
  const again = async () => {
    busy = true;
    try {
      await run();
    } finally {
      busy = false;
      if (!stopped && !doc.hidden) timer = setTimeout(() => void again(), delay);
    }
  };
  const changed = () => {
    clearTimeout(timer);
    if (!doc.hidden && !busy) void again();
  };
  if (!doc.hidden) void again();
  doc.addEventListener("visibilitychange", changed);
  return () => {
    stopped = true;
    clearTimeout(timer);
    doc.removeEventListener("visibilitychange", changed);
  };
}
