import { describe, expect, test } from "bun:test";

import { persistedSpeaker, stampCaptionSpeaker } from "./captionSpeaker";

describe("stampCaptionSpeaker", () => {
  test("names the line after the live talker once it has text", () => {
    expect(stampCaptionSpeaker("", undefined, "hello", "David Zhuang")).toBe(
      "David Zhuang",
    );
  });

  test("an empty placeholder stays unnamed", () => {
    // The placeholder is created right after the previous line finalised,
    // i.e. in a pause, when the live label says little about the next voice.
    expect(stampCaptionSpeaker("", undefined, "", "Kevin Cheng")).toBe("");
    expect(stampCaptionSpeaker("", "", "  ", "Kevin Cheng")).toBe("");
  });

  test("keeps the first label through later rewrites and the final event", () => {
    expect(
      stampCaptionSpeaker("", "David Zhuang", "hello there", "Kevin Cheng"),
    ).toBe("David Zhuang");
    expect(stampCaptionSpeaker("", "David Zhuang", "hello there", null)).toBe(
      "David Zhuang",
    );
  });

  test("a name sent by the backend wins", () => {
    expect(
      stampCaptionSpeaker("Lucy Liu", "David Zhuang", "hello", "Kevin Cheng"),
    ).toBe("Lucy Liu");
  });

  test("no live label leaves the line unnamed", () => {
    expect(stampCaptionSpeaker("", undefined, "hello", null)).toBe("");
  });
});

describe("persistedSpeaker", () => {
  const rows = [
    { start_ms: 1_000, end_ms: 5_000, speaker: "David Zhuang" },
    { start_ms: 5_000, end_ms: 9_000, speaker: "Kevin Cheng" },
    { start_ms: 20_000, end_ms: 25_000, speaker: null },
  ];

  test("finds the row covering the line start", () => {
    expect(persistedSpeaker(rows, 1_000)).toBe("David Zhuang");
    expect(persistedSpeaker(rows, 3_500)).toBe("David Zhuang");
  });

  test("the later row wins at a shared boundary", () => {
    expect(persistedSpeaker(rows, 5_000)).toBe("Kevin Cheng");
  });

  test("a continuation line falls inside the merged row", () => {
    // The backend merges same-speaker lines into one row and re-emits it
    // under the first line's start.
    expect(persistedSpeaker(rows, 8_200)).toBe("Kevin Cheng");
  });

  test("no row yet means no answer", () => {
    expect(persistedSpeaker(rows, 12_000)).toBeUndefined();
    expect(persistedSpeaker([], 1_000)).toBeUndefined();
  });

  test("a row without a name answers with an empty name", () => {
    // The persisted attribution is authoritative even when it names nobody.
    expect(persistedSpeaker(rows, 22_000)).toBe("");
  });
});
