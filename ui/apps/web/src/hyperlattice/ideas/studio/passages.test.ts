import { describe, expect, it } from "vite-plus/test";

import { anchorAt, locatePassage, matches, previewSpan } from "./passages";

describe("Markdown Studio passage identity", () => {
  it("counts overlapping repeated passages, but not blank selections", () => {
    expect(Array.from(matches("banana", "ana"), (match) => match.index)).toEqual([1, 3]);
    expect(Array.from(matches("banana", " "))).toEqual([]);
    expect(locatePassage("banana", "ana")).toBeNull();
  });

  it("retains an overlapping occurrence after an unrelated edit", () => {
    const text = "banana";
    const anchor = anchorAt(text, 3, 6);
    expect(locatePassage(text, "ana", anchor)).toEqual({ start: 3, end: 6 });
    expect(locatePassage("!banana", "ana", anchor)).toEqual({ start: 4, end: 7 });
    expect(locatePassage("bana", "ana", anchor)).toBeNull();
  });

  it("never attaches an edited document's comment without surrounding evidence", () => {
    const anchor = anchorAt("leftTARGETend", 4, 10);
    expect(locatePassage("abcTARGETxyz", "TARGET", anchor)).toBeNull();
    expect(locatePassage("!leftTARGETend", "TARGET", anchor)).toEqual({ start: 5, end: 11 });
  });

  it("maps the correct overlapping preview selection, even across inline markers", () => {
    expect(previewSpan("banana", "ana", 1, 2)).toEqual({ start: 3, end: 6 });
    expect(previewSpan("ban**ana**", "ana", 1, 2)).toEqual({ start: 5, end: 8 });
    expect(previewSpan("banana", "ana", 0, 1)).toBeUndefined();
  });

  it("preserves exact long repetitive anchors but rejects ambiguous edits and previews", () => {
    const text = "a".repeat(60_000);
    const quote = "a".repeat(30_000);
    const anchor = anchorAt(text, 15_000, 45_000);
    expect(anchor.competingScore).toBe(anchor.before.length + anchor.after.length);
    expect(locatePassage(text, quote, anchor)).toEqual({ start: 15_000, end: 45_000 });
    expect(locatePassage("!" + text, quote, anchor)).toBeNull();
    expect(previewSpan(text, quote, 0, 1)).toBeUndefined();
  });

  it("retains whitespace tolerance and treats regex punctuation literally", () => {
    expect(locatePassage("prefix a.\t\n b suffix", "a. b")).toEqual({ start: 7, end: 13 });
    expect(locatePassage("aX b", "a. b")).toBeNull();
  });
});
