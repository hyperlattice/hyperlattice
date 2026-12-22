// Preload installs desktopBridge before web code runs, so module-load detection is reliable.
export const isElectron = typeof window !== "undefined" && window.desktopBridge !== undefined;

/**
 * The frame of the desktop app's window, which has no title bar of its own. The app's
 * `titlebar.js` marks the document before the page loads.
 */
export const windowFrame =
  typeof document === "undefined" ? undefined : document.documentElement.dataset.windowFrame;

/** Whether the page's top bar is the window's title bar: it moves it and holds its buttons. */
export const ownsTitleBar = isElectron || windowFrame !== undefined;
