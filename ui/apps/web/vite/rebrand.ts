import type { Plugin } from "vite-plus";

/** What the bridge says about T3 Code means the other app, not this one. */
const OWN = /[/\\]src[/\\]hyperlattice[/\\]/;
const COPIED = /[/\\](?:apps[/\\]web[/\\]src|packages[/\\][\w-]+[/\\]src)[/\\]/;

/** Not in the middle of a word. The letter of an escape such as `\n` is no part of a word. */
const WORD = String.raw`(?<!(?<!\\)[\w$])`;
/** The same, but after an underscore too, as in `mcp__t3-code__t3_queue`. */
const PART = String.raw`(?<!(?<!\\)[A-Za-z0-9$])`;
const END = String.raw`(?![\w$])`;
/** The list of current models still comes from upstream, as a raw file. */
const MODELS = String.raw`(?<!raw\.githubusercontent\.com/)`;

/** In order: a rule may count on the ones before it. */
const RULES = (
  [
    [`${MODELS}pingdotgg/t3code`, "hyperlattice/hyperlattice"],
    ["T3[ -]Code", "Hyperlattice"],
    // T3 Chat is another product.
    [`${WORD}T3${END}(?![ -]Chat)`, "Hyperlattice"],
    [`${WORD}T3Code${END}`, "Hyperlattice"],
    [`${WORD}T3CODE_`, "HYPERLATTICE_APP_"],
    [`${WORD}T3_(?=[A-Z])`, "HYPERLATTICE_"],
    // Agents know the app's tools as `mcp__hyperlattice__hl_…`; they may use 64 characters.
    [String.raw`t3\[-_( ?)\](\??)code`, "hyperlattice"],
    [`${PART}t3[-_]code(?![A-Za-z0-9$])`, "hyperlattice"],
    [`${PART}t3(?=[_.]widget[_.]set)`, "hl"],
    // The terminal's compiled part asks for `t3_write_pty` by that name.
    [`${PART}t3_(?!write_pty)`, "hl_"],
    [`(?<!pingdotgg/)${PART}t3code(?![A-Za-z0-9$])`, "hyperlattice"],
    ["refs/t3/", "refs/hyperlattice/"],
    [`${WORD}t3-(?=(?:thread|citation|context)["'\`:])`, "hyperlattice-"],
    [`${WORD}t3-(?=(?:mode-limit|sender-thread|tool-exposure)${END})`, "hyperlattice-"],
    // The folder and file that a project keeps its settings in.
    [String.raw`(?<![\w)\]?.])\.t3(?![\w$-])`, ".hyperlattice"],
    [String.raw`(?<![\w.-])t3\.json`, "hyperlattice.json"],
    [String.raw`@t3\.codes`, "@hyperlattice.ca"],
    // Commands that people and agents can run: see `hyperlattice app` in crates/cli.
    ["(?:sudo )?npx t3(?:@latest)? ", "hyperlattice app "],
    ["(?<=[\"'`])t3 (?=[a-z$./-])", "hyperlattice app "],
    ["(?<=`)t3(?=\\\\?`)", "hyperlattice app"],
    // An example of a prefix for branches.
    ["t3( \\S+ )t3/", "team$1team/"],
    ["t3/add-search", "team/add-search"],
    // A word in a sentence, in any language.
    [String.raw`(?<![\w$/@.:=-])t3(?= \p{L})`, "hyperlattice app"],
    ["(?<= )t3(?=[\"'`])", "hyperlattice app"],
  ] as const
).map(([pattern, name]) => [new RegExp(pattern, "gu"), name] as const);

export function rebrand(text: string) {
  return /t3|pingdotgg/i.test(text)
    ? RULES.reduce((renamed, [pattern, name]) => renamed.replace(pattern, name), text)
    : text;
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
