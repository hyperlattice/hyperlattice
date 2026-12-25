import "./background.css";

import type { Backdrop } from "./backdrop";
import { getOptions, isShown, subscribeOptions } from "./options";

const ATTRIBUTE = "data-hyperlattice-background";
const listeners = new Set<() => void>();
let broken = false;

/** Whether the chosen background could not be shown, for the settings to say so. */
export const isBroken = () => broken;
export function subscribeBroken(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}
function setBroken(next: boolean) {
  if (next === broken) return;
  broken = next;
  for (const listener of listeners) listener();
}

/**
 * Puts the background behind the whole page and keeps it as the settings say. It is no part of
 * React's tree, so it is there before the app is, and costs no renders.
 */
export function startBackground(): void {
  const root = document.documentElement;
  let layer: HTMLElement | undefined;
  let backdrop: Backdrop | undefined;
  /** What draws it. Most people have no background, so it is not loaded with the app. */
  let drawing: typeof import("./backdrop") | undefined;
  let loading = false;
  const load = async () => {
    if (loading) return;
    loading = true;
    try {
      drawing = await import("./backdrop");
      apply();
    } catch (problem) {
      fail(problem);
    }
    loading = false;
  };
  const remove = () => {
    backdrop?.close();
    layer?.remove();
    backdrop = layer = undefined;
    root.removeAttribute(ATTRIBUTE);
  };
  const fail = (problem: unknown) => {
    console.error("The background can't be shown.", problem);
    remove();
    setBroken(true);
  };
  const apply = () => {
    try {
      const options = getOptions();
      if (!isShown(options)) {
        remove();
        setBroken(false);
        return;
      }
      if (drawing === undefined) {
        // Already see-through, or the app would change its look a moment after it opens.
        root.setAttribute(ATTRIBUTE, options.area);
        void load();
        return;
      }
      if (layer === undefined) {
        layer = document.createElement("div");
        layer.dataset.backdrop = "page";
        layer.ariaHidden = "true";
        document.body.prepend(layer);
        backdrop = drawing.createBackdrop(layer, {
          settled: (problem) => {
            if (problem !== null) {
              console.error("The background can't be shown.", problem);
              root.removeAttribute(ATTRIBUTE);
            } else if (isShown(getOptions())) {
              root.setAttribute(ATTRIBUTE, getOptions().area);
            }
            setBroken(problem !== null);
          },
        });
      }
      if (!broken) root.setAttribute(ATTRIBUTE, options.area);
      backdrop?.update(options);
    } catch (problem) {
      fail(problem);
    }
  };
  subscribeOptions(apply);
  apply();
}
