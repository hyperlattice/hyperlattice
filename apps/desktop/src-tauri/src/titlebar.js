// Runs before every page of the window: the start page, the interface, and any page that fails.
// The window has no title bar of its own, so this draws its buttons and lets the page's top strip
// move it. On macOS the system draws the buttons.
const MAC = /^Mac/.test(navigator.platform);
const ACTIONS = ["minimize", "toggle_maximize", "close"];
/** The height of the strip that moves the window where a page has no header. */
const STRIP = MAC ? 52 : 40;
const CLICKABLE =
  "a, button, input, select, textarea, label, summary, iframe, video," +
  '[contenteditable]:not([contenteditable="false"]), [tabindex]:not([tabindex^="-"]),' +
  "[role=button], [role=link], [role=tab], [role=menuitem], [role=option], [role=separator]," +
  "[role=checkbox], [role=radio], [role=switch], [role=slider], [data-drag-region-clipped-no-drag]";

let host = null;
let buttons = [];

async function control(action) {
  try {
    show(await window.__TAURI_INTERNALS__.invoke("window_control", { action }));
  } catch (error) {
    console.error(`The window did not react to ${action}.`, error);
  }
}

function show({ maximized, fullscreen }) {
  document.documentElement.toggleAttribute("data-window-fullscreen", fullscreen);
  if (!host) return;
  host.hidden = fullscreen;
  host.toggleAttribute("data-maximized", maximized);
  const label = maximized ? "Restore" : "Maximize";
  buttons[1].ariaLabel = label;
  buttons[1].title = label;
}

/** Whether a press moves the window. The interface marks its headers for Electron with classes. */
function moves(event) {
  for (const element of event.composedPath()) {
    if (!(element instanceof Element)) continue;
    if (element === host || element.matches(CLICKABLE)) return false;
    const classes = element.getAttribute("class") ?? "";
    if (classes.includes("[-webkit-app-region:no-drag]")) return false;
    if (classes.includes("[-webkit-app-region:drag]")) return true;
    if (element.classList.contains("drag-region")) return true;
  }
  return event.clientY < STRIP;
}

function draw() {
  host = document.createElement("div");
  host.id = "window-controls";
  host.role = "group";
  host.ariaLabel = "Window";
  const shadow = host.attachShadow({ mode: "open" });
  const style = new CSSStyleSheet();
  style.replaceSync(`
    :host {
      position: fixed; inset: 0 0 auto auto; z-index: 2147483647; display: flex;
      height: var(--workspace-topbar-height, ${STRIP}px);
      color: var(--foreground, CanvasText); -webkit-app-region: no-drag; user-select: none;
    }
    :host([hidden]) { display: none; }
    button {
      display: grid; place-items: center; width: 46px; height: 100%; margin: 0; padding: 0;
      border: 0; border-radius: 0; background: transparent; color: inherit; cursor: default;
      outline: none; transition: background-color 100ms;
    }
    button:hover { background: color-mix(in srgb, currentColor 10%, transparent); }
    button:active { background: color-mix(in srgb, currentColor 16%, transparent); }
    button:last-child:hover { background: #c42b1c; color: #fff; }
    button:last-child:active { background: #b2271a; color: #fff; }
    button:focus-visible { box-shadow: inset 0 0 0 2px currentColor; }
    svg { width: 10px; height: 10px; fill: none; stroke: currentColor; }
    :host([data-maximized]) .maximize, :host(:not([data-maximized])) .restore { display: none; }
    @media (prefers-reduced-motion: reduce) { button { transition: none; } }
  `);
  shadow.adoptedStyleSheets = [style];
  const glyphs = [
    { minimize: "M0 5.5h10" },
    {
      maximize: "M1.5.5h7a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1z",
      restore:
        "M1.5 2.5h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1h-5a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1zM2.5.5h5a2 2 0 0 1 2 2v5",
    },
    { close: "M.5.5l9 9M9.5.5l-9 9" },
  ];
  buttons = glyphs.map((shapes, index) => {
    const button = document.createElement("button");
    button.type = "button";
    // Out of the tab order, as in every other window. Alt+Space opens the system's own menu.
    button.tabIndex = -1;
    button.dataset.action = ACTIONS[index];
    button.ariaLabel = button.title = ["Minimize", "Maximize", "Close"][index];
    for (const [name, path] of Object.entries(shapes)) {
      const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      svg.setAttribute("class", name);
      svg.setAttribute("viewBox", "0 0 10 10");
      svg.setAttribute("aria-hidden", "true");
      const line = document.createElementNS("http://www.w3.org/2000/svg", "path");
      line.setAttribute("d", path);
      svg.append(line);
      button.append(svg);
    }
    return button;
  });
  shadow.append(...buttons);
}

/** Beside the body: dialogs make what is in the body inert, and a later drag region would win. */
function place() {
  document.documentElement.dataset.windowFrame = MAC ? "macos" : "controls";
  if (host) document.documentElement.append(host);
}

if (!MAC) draw();
if (document.documentElement) place();
else {
  const observer = new MutationObserver(() => {
    if (!document.documentElement) return;
    observer.disconnect();
    place();
  });
  observer.observe(document, { childList: true });
}
document.addEventListener("DOMContentLoaded", () => {
  place();
  void control("state");
});

// The buttons belong to the window. A press on them does not close a menu or a dialog of the page.
for (const type of ["pointerdown", "pointerup", "mousedown", "mouseup", "click", "contextmenu"]) {
  window.addEventListener(
    type,
    (event) => {
      if (!host || !event.composedPath().includes(host)) return;
      event.stopImmediatePropagation();
      if (type === "mousedown" || type === "contextmenu") event.preventDefault();
      if (type !== "click") return;
      const button = event.composedPath().find((element) => buttons.includes(element));
      if (button) void control(button.dataset.action);
    },
    true,
  );
}

// WebView2 moves the window itself where the page's CSS says `app-region: drag`, and sends no
// event for it. These cover the other webviews and the places that have no such CSS.
window.addEventListener("mousedown", (event) => {
  if (event.button !== 0 || event.defaultPrevented || !moves(event)) return;
  event.preventDefault();
  if (event.detail < 2) void control("drag");
  else if (event.detail === 2 && !MAC) void control("toggle_maximize");
});
window.addEventListener("mouseup", (event) => {
  // macOS zooms when the second click ends.
  if (MAC && event.button === 0 && event.detail === 2 && moves(event)) {
    void control("toggle_maximize");
  }
});
window.addEventListener("contextmenu", (event) => {
  if (!event.defaultPrevented && moves(event)) event.preventDefault();
});

// The system changes the state too: Win+Up, a drag to the top of the screen, a double click.
let pending = 0;
window.addEventListener("resize", () => {
  clearTimeout(pending);
  pending = setTimeout(() => void control("state"), 60);
});
