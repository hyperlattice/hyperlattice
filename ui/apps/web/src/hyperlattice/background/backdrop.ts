import {
  pictureRect,
  createShapes,
  parseArt,
  pictureToCells,
  PICTURE_CHARACTERS,
  type Range,
} from "./ascii";
import { Glyphs, type Ink } from "./glyphs";
import { cell, CHARACTERS, type Grid, LEVELS, MAX_CHARACTERS, PRIMARY, TEXT } from "./grid";
import { type Media, openMedia } from "./media";
import type { BackgroundOptions } from "./options";
import { DRAW } from "./scenes";

/** Scenes start here, where every one of them has something to show. */
const START = 24;
/** After this long without the app in front, it stops moving. */
const IDLE = 60_000;
/** Pixels. The largest characters of pasted ASCII art. */
const MAX_ART = 40;

/** One way to fill the box. It says how it moves and draws when it is asked to. */
interface Show {
  readonly element: HTMLElement;
  readonly glyphs?: Glyphs;
  readonly moves: Media["moves"];
  resize(width: number, height: number): void;
  draw(seconds: number): void;
  go(speed: number): void;
  close(): void;
}

export interface Backdrop {
  update(options: BackgroundOptions): void;
  close(): void;
}

export interface BackdropSettings {
  /** The most frames in a second. */
  readonly rate?: number;
  /** Called with `null` once the picture is there, or with why it is not. */
  readonly settled?: (problem: unknown) => void;
}

/** The part of a second a frame took, for checking how much this costs. */
export const cost = { frames: 0, milliseconds: 0, cells: 0 };

const isDark = () => document.documentElement.classList.contains("dark");

/**
 * Shows a background in `host`, which gives its size and, by its `color` and `caret-color`,
 * the theme's colors. Everything about it stops while nobody can see it.
 */
export function createBackdrop(
  host: HTMLElement,
  { rate = 24, settled = () => {} }: BackdropSettings = {},
): Backdrop {
  const calm = window.matchMedia("(prefers-reduced-motion: reduce)");
  const ending = new AbortController();
  const { signal } = ending;
  let options: BackgroundOptions | undefined;
  let made = "";
  let show: Show | undefined;
  let seconds = START;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let request = 0;
  let last = 0;
  let idle = false;
  let idleTimer: ReturnType<typeof setTimeout> | undefined;
  let seen = true;
  let ink = "";

  const readInk = (): Ink => {
    const style = getComputedStyle(host);
    return { text: style.color, primary: style.caretColor };
  };

  const fail = (problem: unknown) => {
    stop();
    show?.close();
    show?.element.remove();
    show = undefined;
    settled(problem);
  };
  /** A mistake in here must never reach the app. */
  const safely = (work: () => void) => {
    try {
      work();
    } catch (problem) {
      fail(problem);
    }
  };

  function stop() {
    clearTimeout(timer);
    cancelAnimationFrame(request);
    timer = undefined;
    request = 0;
  }

  const speed = () =>
    options === undefined || (calm.matches && !options.motion) ? 0 : options.speed / 100;
  const running = () =>
    show !== undefined && show.moves !== false && speed() > 0 && !document.hidden && !idle && seen;

  function wait(spent = 0) {
    timer = setTimeout(
      () => {
        request = requestAnimationFrame(step);
        // The animation frame comes up to one screen refresh later. Where frames take long, they
        // come less often, so the app always has most of the time.
      },
      Math.max(1_000 / rate - 6, spent * 3),
    );
  }

  function step(now: number) {
    if (!running()) return stop();
    safely(() => {
      const passed = Math.min(0.1, (now - last) / 1_000) * speed();
      last = now;
      seconds += passed;
      const from = performance.now();
      show?.draw(passed);
      cost.frames++;
      const spent = performance.now() - from;
      cost.milliseconds += spent;
      wait(spent);
    });
  }

  /** Starts or stops it, whichever fits what is going on now. */
  function settle() {
    stop();
    const go = running();
    show?.go(go ? speed() : 0);
    if (!go || (show?.moves === "itself" && !show.glyphs)) return;
    last = performance.now();
    wait();
  }

  function resize() {
    const { clientWidth, clientHeight } = host;
    if (!show || clientWidth === 0 || clientHeight === 0) return;
    ink = JSON.stringify([readInk(), isDark()]);
    show.resize(clientWidth, clientHeight);
  }

  function open(next: BackgroundOptions): Show | Promise<Show> {
    const size = () => options!.size;
    if (next.show === "none") throw new Error("There is nothing to show");
    if (next.show !== "own") {
      const scene = DRAW[next.show];
      return charactersShow(CHARACTERS, size, "itself", (grid) => {
        grid.cells.fill(0);
        scene(seconds, grid);
      });
    }
    const { own } = next;
    if (own === null) throw new Error("There is nothing to show");
    if (own.kind === "text") return artShow(own.text, next.drift);
    return openMedia(own.kind, own.id).then((media) =>
      next.ascii ? mediaShow(media, next.colors, size) : plainShow(media),
    );
  }

  /** Shows a grid of characters that `fill` fills. */
  function charactersShow(
    characters: Iterable<string>,
    size: () => number,
    moves: Media["moves"],
    fill: (grid: Grid, passed: number, resized: boolean) => void,
  ): Show {
    const list = Array.from(characters);
    const glyphs = new Glyphs(document.createElement("canvas"), () => safely(resize));
    const draw = (passed: number, resized = false) => {
      fill(glyphs.grid, passed, resized);
      cost.cells += glyphs.paint();
    };
    return {
      element: glyphs.canvas,
      glyphs,
      moves,
      resize: (width, height) => {
        glyphs.setup(width, height, size(), list, readInk());
        draw(0, true);
      },
      draw,
      go: () => {},
      close: () => {},
    };
  }

  function artShow(text: string, drift: boolean): Show {
    const art = parseArt(text);
    const characters = art.characters.slice(0, MAX_CHARACTERS);
    const index = new Map(characters.map((character, at) => [character, at]));
    const shown = charactersShow(
      characters,
      () => MAX_ART,
      drift ? "itself" : false,
      (grid) => {
        grid.cells.fill(0);
        const left = Math.floor((grid.cols - art.cols) / 2);
        const top = Math.floor((grid.rows - art.lines.length) / 2);
        art.lines.forEach((line, row) => {
          const y = top + row;
          if (y < 0 || y >= grid.rows) return;
          line.forEach((character, column) => {
            const x = left + column;
            const at = index.get(character);
            if (at === undefined || x < 0 || x >= grid.cols) return;
            // Light that slowly passes over it.
            const wave = drift ? Math.sin(column * 0.05 + row * 0.11 - seconds * 0.5) : 1;
            const level = Math.min(LEVELS - 1, Math.floor((0.72 + 0.28 * wave) * LEVELS));
            grid.cells[y * grid.cols + x] = cell(at, level, wave > 0.93 && drift ? PRIMARY : TEXT);
          });
        });
      },
    );
    return {
      ...shown,
      resize: (width, height) => {
        // As large as fits, so it shows beside the messages too.
        const wide = width / (art.cols * 0.6 + 4);
        const high = height / (art.lines.length * 1.2 + 3);
        const wanted = Math.max(3, Math.min(MAX_ART, wide, high));
        shown.glyphs!.setup(width, height, wanted, characters, readInk());
        shown.draw(0);
      },
      draw: (passed) => {
        shown.draw(passed);
        const x = Math.sin(seconds * 0.21) * 14;
        const y = Math.sin(seconds * 0.16 + 1) * 10;
        shown.element.style.transform = drift
          ? `translate(${x.toFixed(2)}px, ${y.toFixed(2)}px)`
          : "";
      },
    };
  }

  function mediaShow(media: Media, colors: boolean, size: () => number): Show {
    const sample = document.createElement("canvas");
    const context = sample.getContext("2d", { willReadFrequently: true });
    if (!context) throw new Error("This browser has no canvas");
    const count = PICTURE_CHARACTERS.length;
    let shapes: Uint16Array | undefined;
    let range: Range | undefined;
    const shown = charactersShow(
      PICTURE_CHARACTERS,
      size,
      media.moves === false ? false : "frames",
      (grid, passed, resized) => {
        media.advance(passed);
        if (resized) {
          sample.width = grid.cols * 2;
          sample.height = grid.rows * 2;
          shapes = createShapes(shown.glyphs!.coverage(count));
          range = undefined;
        }
        const part = pictureRect(
          media.width, media.height, grid.cols, grid.rows * grid.aspect, options!.fit,
        );
        context.clearRect(0, 0, sample.width, sample.height);
        context.drawImage(
          media.element,
          part.x,
          part.y,
          part.width,
          part.height,
          0,
          0,
          sample.width,
          sample.height,
        );
        const { data } = context.getImageData(0, 0, sample.width, sample.height);
        range = pictureToCells(data, grid, shapes!, { dark: isDark(), before: range });
      },
    );
    shown.glyphs!.tint = colors ? sample : null;
    shown.glyphs!.byPixels = media.moves !== false;
    return {
      ...shown,
      go: (rate) => (rate > 0 ? media.play(rate) : media.pause()),
      close: () => media.close(),
    };
  }

  const plainShow = (media: Media): Show => ({
    element: media.element,
    moves: media.moves,
    resize: () => {},
    draw: (passed) => media.advance(passed),
    go: (rate) => (rate > 0 ? media.play(rate) : media.pause()),
    close: () => media.close(),
  });

  function present(next: Show) {
    show?.close();
    show?.element.remove();
    show = next;
    next.element.dataset.backdropPicture = next.glyphs ? "characters" : "plain";
    resize();
    host.append(next.element);
    settle();
    settled(null);
  }

  function update(next: BackgroundOptions) {
    const before = options;
    options = next;
    host.style.setProperty("--backdrop-strength", `${next.strength}%`);
    host.dataset.backdropFit = next.fit;
    host.style.setProperty("--backdrop-blur", `${next.blur}px`);
    host.toggleAttribute(
      "data-backdrop-own",
      next.show === "own" && next.own !== null && next.own.kind !== "text",
    );
    const key = JSON.stringify(
      next.show === "own"
        ? [
            next.own,
            next.own?.kind === "text" ? next.drift : [next.ascii, next.ascii && next.colors],
          ]
        : next.show,
    );
    safely(() => {
      if (key !== made) {
        made = key;
        const opened = open(next);
        if (!(opened instanceof Promise)) return present(opened);
        opened.then(
          (loaded) => {
            // Something else was chosen, or all of it was closed, while the file was read.
            if (signal.aborted || made !== key) loaded.close();
            else safely(() => present(loaded));
          },
          (problem: unknown) => {
            if (!signal.aborted && made === key) fail(problem);
          },
        );
        return;
      }
      if (before?.size !== next.size || before.fit !== next.fit) resize();
      if (before?.speed !== next.speed || before.motion !== next.motion) settle();
    });
  }

  const again = () => safely(settle);
  const sizes = new ResizeObserver(() => safely(resize));
  sizes.observe(host);
  const sight = new IntersectionObserver((entries) => {
    seen = entries.at(-1)?.isIntersecting ?? true;
    again();
  });
  sight.observe(host);
  // Themes change the root's classes, its theme id or its style.
  const theme = new MutationObserver(() => {
    if (JSON.stringify([readInk(), isDark()]) !== ink) safely(resize);
  });
  theme.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["class", "style", "data-theme-id"],
  });
  calm.addEventListener("change", again, { signal });
  document.addEventListener("visibilitychange", again, { signal });
  window.addEventListener(
    "blur",
    () => {
      clearTimeout(idleTimer);
      idleTimer = setTimeout(() => {
        // Focus in a frame inside the app is still the app.
        idle = !document.hasFocus();
        again();
      }, IDLE);
    },
    { signal },
  );
  window.addEventListener(
    "focus",
    () => {
      clearTimeout(idleTimer);
      if (!idle) return;
      idle = false;
      again();
    },
    { signal },
  );

  return {
    update,
    close: () => {
      ending.abort();
      clearTimeout(idleTimer);
      stop();
      sizes.disconnect();
      sight.disconnect();
      theme.disconnect();
      show?.close();
      show?.element.remove();
      show = undefined;
    },
  };
}
