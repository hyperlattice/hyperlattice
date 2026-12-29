import { navigateTo, timelineIn } from "../pointerTimeline";

const PAINT_MS = 2000;

/** The row that a place is in now, if the timeline has it. */
function rowOf(column: Element, place: readonly string[]) {
  const state = timelineIn(column)?.list.getState();
  return place.find((key) => state?.indexByKey(key) !== undefined);
}

/**
 * Shows the first of these places at the top. `load` gets an older part of the thread, for when the
 * timeline starts after it. Says no if none can be shown.
 */
export async function showFirst(
  column: Element,
  places: readonly (readonly string[])[],
  load: ((message: string) => Promise<void>) | null,
): Promise<boolean> {
  const [first] = places;
  if (!first) return false;
  if (load && first[0] !== undefined && rowOf(column, first) === undefined) {
    await load(first[0]);
    const view = column.ownerDocument.defaultView ?? window;
    const end = Date.now() + PAINT_MS;
    while (rowOf(column, first) === undefined && Date.now() < end) {
      await new Promise((painted) => view.setTimeout(painted, 50));
    }
  }
  const timeline = timelineIn(column);
  for (const place of places) {
    const row = rowOf(column, place);
    if (!timeline || row === undefined) continue;
    timeline.viewport.navigate({ releasesFollow: true });
    navigateTo(
      timeline,
      { anchor: `row:${row}`, x: 0, y: 0 },
      0,
      false,
      () => true,
      () => {},
    );
    return true;
  }
  return false;
}
