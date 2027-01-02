import { describe, expect, it } from "vitest";
import {
  addFilterPattern,
  filtersToText,
  globToRegExp,
  normalizePattern,
  parseFilterLines,
  pathMatchesFilters,
  pathMatchesPattern,
  removeFilterPattern,
} from "../lib/filterPatterns";

describe("filter editor logic", () => {
  it("parses multiline filter input", () => {
    expect(parseFilterLines("*.txt\n  *.doc \n\n")).toEqual(["*.txt", "*.doc"]);
  });

  it("adds unique patterns only", () => {
    expect(addFilterPattern(["*.txt"], "*.doc")).toEqual(["*.txt", "*.doc"]);
    expect(addFilterPattern(["*.txt"], "*.txt")).toEqual(["*.txt"]);
    expect(addFilterPattern(["*.txt"], "  ")).toEqual(["*.txt"]);
  });

  it("removes patterns by index", () => {
    expect(removeFilterPattern(["a", "b", "c"], 1)).toEqual(["a", "c"]);
    expect(removeFilterPattern(["a"], -1)).toEqual(["a"]);
    expect(removeFilterPattern(["a"], 5)).toEqual(["a"]);
  });

  it("serializes patterns for textarea display", () => {
    expect(filtersToText(["*.tmp", "Thumbs.db"])).toBe("*.tmp\nThumbs.db");
  });
});

describe("filter pattern matching", () => {
  it("normalizes bare patterns to any depth", () => {
    expect(normalizePattern("*.txt")).toBe("**/*.txt");
    expect(normalizePattern("sub/*.doc")).toBe("sub/*.doc");
  });

  it("matches paths with wildcards", () => {
    expect(pathMatchesPattern("notes.txt", "*.txt")).toBe(true);
    expect(pathMatchesPattern("deep/notes.txt", "*.txt")).toBe(true);
    expect(pathMatchesPattern("notes.tmp", "*.txt")).toBe(false);
  });

  it("applies include and exclude lists", () => {
    const filters = {
      include: ["*.txt"],
      exclude: ["*.tmp"],
    };
    expect(pathMatchesFilters("a.txt", filters)).toBe(true);
    expect(pathMatchesFilters("dir/a.txt", filters)).toBe(true);
    expect(pathMatchesFilters("a.tmp", filters)).toBe(false);
    expect(pathMatchesFilters("pic.png", filters)).toBe(false);
  });

  it("allows all paths when include is empty", () => {
    expect(
      pathMatchesFilters("anything.bin", { include: [], exclude: ["*.tmp"] }),
    ).toBe(true);
    expect(
      pathMatchesFilters("skip.tmp", { include: [], exclude: ["*.tmp"] }),
    ).toBe(false);
  });

  it("builds regex for double-star segments including zero segments", () => {
    expect(globToRegExp("**/*.txt").test("a/b/c.txt")).toBe(true);
    expect(globToRegExp("foo/**/bar.txt").test("foo/bar.txt")).toBe(true);
    expect(globToRegExp("foo/**/bar.txt").test("foo/x/y/bar.txt")).toBe(true);
  });

  it("ignores blank filter entries", () => {
    expect(
      pathMatchesFilters("a.txt", { include: ["   ", ""], exclude: ["  "] }),
    ).toBe(true);
    expect(pathMatchesPattern("a.txt", "   ")).toBe(false);
  });
});
