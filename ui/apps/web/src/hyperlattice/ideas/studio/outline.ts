import { LARGE_MARKDOWN_CHUNK_MAX_CHARS, splitMarkdown } from "@t3tools/shared/markdownChunks";
import { maskMarkdownFrontmatter } from "@t3tools/shared/markdownFrontmatter";
import type { Element, Root } from "hast";
import { markdownHeadingSlug } from "~/components/chat/markdownFragments";
import { markdownTree } from "~/markdown/wordsHast";

export type StudioHeading = {
  label: string;
  level: number;
  offset: number;
  fragment: string;
};

function headingLabel(node: Element): string {
  return node.children.map((child): string => {
    if (child.type === "text") return child.value;
    if (child.type === "element") return headingLabel(child);
    return "";
  }).join("");
}

function chunkHeadings(text: string, math: boolean): StudioHeading[] {
  const headings: StudioHeading[] = [];
  if (text.length > LARGE_MARKDOWN_CHUNK_MAX_CHARS || !/^\uFEFF? {0,3}(?:#|=|-|>|<h[1-6])/im.test(text)) {
    return headings;
  }
  const visit = (node: Root | Element) => {
    for (const child of node.children) {
      if (child.type !== "element") continue;
      if (!/^h[1-6]$/.test(child.tagName)) {
        visit(child);
        continue;
      }
      const offset = child.position?.start.offset;
      if (offset === undefined) continue;
      headings.push({
        label: headingLabel(child).trim() || "Untitled heading",
        level: Number(child.tagName[1]),
        offset,
        fragment: markdownHeadingSlug(child),
      });
    }
  };
  visit(markdownTree(maskMarkdownFrontmatter(text), { math }));
  return headings;
}

// Keep only the last document's chunk-local offsets and unsuffixed slugs.
// Even unchanged chunks can move or inherit different duplicate numbers.
export type OutlineCache = {
  math?: boolean;
  chunks?: Map<string, StudioHeading[]>;
};

export function studioOutline(
  text: string,
  math: boolean,
  split = splitMarkdown(text, undefined, { math, mathHtmlBlocks: true }),
  cache: OutlineCache = {},
): StudioHeading[] {
  const previous = cache.math === math ? cache.chunks : undefined;
  const current = new Map<string, StudioHeading[]>();
  const headings: StudioHeading[] = [];
  const taken = new Set<string>();
  const suffixes = new Map<string, number>();
  let start = 0;
  for (const chunk of split.chunks) {
    const local = current.get(chunk.text) ??
      previous?.get(chunk.text) ??
      chunkHeadings(chunk.text, math);
    current.set(chunk.text, local);
    for (const heading of local) {
      const slug = heading.fragment;
      let fragment = slug;
      if (slug) {
        let suffix = suffixes.get(slug) ?? 0;
        while (taken.has(fragment)) fragment = `${slug}-${++suffix}`;
        suffixes.set(slug, suffix);
        taken.add(fragment);
      }
      headings.push({ ...heading, offset: start + heading.offset, fragment });
    }
    start += chunk.text.length + 1;
  }
  cache.chunks = current;
  cache.math = math;
  return headings;
}
