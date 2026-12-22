import type { Plugin } from "vite-plus";

/** What the bridge says about T3 Code means the other app, not this one. */
const OWN = /[/\\]src[/\\]hyperlattice[/\\]/;
const COPIED = /[/\\](?:apps[/\\]web[/\\]src|packages[/\\][\w-]+[/\\]src)[/\\]/;

export function rebrand(text: string) {
  return text
    .replaceAll("T3 Code", "Hyperlattice")
    .replaceAll("T3 Connect", "Hyperlattice Connect")
    // The list of current models still comes from upstream, as a raw file.
    .replace(/(?<!raw\.githubusercontent\.com\/)pingdotgg\/t3code/g, "hyperlattice/hyperlattice")
    .replace(/\bT3 (?=(?:server|system|desktop|team|home|environment|host)\b)/g, "Hyperlattice ");
}

/**
 * Puts Hyperlattice's name into the copied interface as it is built, so that its source, and the
 * translations that are looked up by it, stay as they are upstream.
 */
export function rebrandPlugin(): Plugin {
  return {
    name: "hyperlattice:rebrand",
    enforce: "post",
    transform(code, id) {
      const [file = id] = id.split("?");
      if (!COPIED.test(file) || OWN.test(file)) return;
      const renamed = rebrand(code);
      return renamed === code ? undefined : { code: renamed, map: null };
    },
    transformIndexHtml: { order: "post", handler: rebrand },
  };
}
