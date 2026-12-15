import { describe, expect, it } from "vitest";

import { defaults, parseSettings, smoothingLevels } from "./settings";

describe("portable settings", () => {
  it("preserves pointer defaults for old settings and roundtrips all smoothing levels", () => {
    expect(parseSettings({ ...defaults, smoothing: undefined }).smoothing).toBe(
      "auto",
    );
    for (const smoothing of Object.keys(smoothingLevels)) {
      const saved = JSON.stringify(parseSettings({ ...defaults, smoothing }));
      expect(parseSettings(JSON.parse(saved)).smoothing).toBe(smoothing);
    }
  });

  it("roundtrips preferences without device paths or arbitrary app state", () => {
    const parsed = parseSettings({
      ...defaults,
      directory: "C:/private",
      drawing: {
        currentItemStrokeWidthKey: "bold",
        currentItemCustomStrokeWidth: 7.5,
        currentItemStrokeColor: "#abcd",
        currentItemOpacity: 55,
        currentItemTextMode: "latex",
        fileHandle: "private",
        width: 900,
      },
    });
    const exported = JSON.parse(JSON.stringify(parsed));
    expect(exported.directory).toBeUndefined();
    expect(exported.drawing).toEqual({
      currentItemStrokeWidthKey: "bold",
      currentItemCustomStrokeWidth: 7.5,
      currentItemStrokeColor: "#abcd",
      currentItemOpacity: 55,
      currentItemTextMode: "latex",
    });
    expect(parseSettings(exported)).toEqual(parsed);
  });

  it("migrates unversioned preferences but rejects future versions", () => {
    expect(parseSettings({ ...defaults, version: undefined }).version).toBe(1);
    expect(() => parseSettings({ ...defaults, version: 2 })).toThrow();
  });

  it.each([
    { holdMs: 0 },
    { smoothing: "constructor" },
    { smoothing: "invalid" },
    { smoothing: 1 },
    { drawing: { currentItemTextMode: "global" } },
    { holdMs: Infinity },
    { theme: "anything" },
    { drawing: { currentItemOpacity: NaN } },
    { drawing: { currentItemRoughness: Infinity } },
    { drawing: { currentItemStrokeColor: "#12345" } },
    { drawing: { currentItemStrokeColor: "url(https://example.org)" } },
    { drawing: { currentItemStrokeWidthKey: "huge" } },
    { drawing: { currentItemCustomStrokeWidth: 0 } },
    { drawing: { currentItemCustomStrokeWidth: 33 } },
    { drawing: { currentItemCustomStrokeWidth: Infinity } },
    { drawing: { currentItemCustomStrokeWidth: "3" } },
  ])("rejects invalid settings: %j", (patch) => {
    expect(() => parseSettings({ ...defaults, ...patch })).toThrow();
  });
});
