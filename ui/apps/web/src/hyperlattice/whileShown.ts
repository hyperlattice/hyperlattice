/**
 * Runs something now, and again `delay` after each time it is done. It rests while `doc` is
 * hidden, and runs at once when that shows again.
 */
export function whileShown(run: () => Promise<void>, delay: number, doc = document): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let busy = false;
  let pending = false;
  let stopped = false;

  const again = async () => {
    if (stopped || doc.hidden) return;
    if (busy) {
      pending = true;
      return;
    }
    busy = true;
    do {
      pending = false;
      try {
        await run();
      } catch {
        // A failed read should not stop the next refresh.
      }
    } while (pending && !stopped && !doc.hidden);
    busy = false;
    if (!stopped && !doc.hidden) timer = setTimeout(() => void again(), delay);
  };
  const changed = () => {
    clearTimeout(timer);
    void again();
  };
  doc.addEventListener("visibilitychange", changed);
  void again();
  return () => {
    stopped = true;
    clearTimeout(timer);
    doc.removeEventListener("visibilitychange", changed);
  };
}
