import { describe, expect, it } from "vitest";

import { ThumbnailCache } from "./thumbnailCache";

describe("gallery preview budget", () => {
  it("evicts by recency and accounts for replacements and oversized entries", () => {
    const cache = new ThumbnailCache(12);
    cache.put("a", "1", "123");
    cache.put("b", "1", "456");
    expect(cache.get("a")?.image).toBe("123");
    cache.put("c", "2", "789");
    expect(cache.get("b")).toBeUndefined();
    cache.put("a", "3", "def");
    expect(cache.get("c")?.revision).toBe("2");
    cache.put("a", "4", "1234567");
    expect(cache.get("a")).toBeUndefined();
    cache.retain([]);
    expect(cache.get("c")).toBeUndefined();
  });
});
