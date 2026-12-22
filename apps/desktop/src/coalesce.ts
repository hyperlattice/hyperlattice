/**
 * Turns a burst of requests into one run of `load`, `delay` milliseconds after the first.
 * Runs never overlap, so an older answer cannot replace a newer one.
 */
export function coalesce(load: () => Promise<void>, delay: number) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running = false;
  let again = false;

  const now = async () => {
    clearTimeout(timer);
    timer = undefined;
    if (running) {
      again = true;
      return;
    }
    running = true;
    await load();
    running = false;
    if (again) {
      again = false;
      request();
    }
  };
  const request = () => {
    timer ??= setTimeout(() => void now(), delay);
  };
  const cancel = () => {
    clearTimeout(timer);
    again = false;
  };
  return { now, request, cancel };
}
