import { describe, expect, it } from "vitest";
import { formatDisplayPath } from "../lib/formatPath";

describe("formatDisplayPath", () => {
  it("strips Windows verbatim drive prefix", () => {
    expect(formatDisplayPath("\\\\?\\C:\\Users\\Alex\\Pictures")).toBe(
      "C:\\Users\\Alex\\Pictures",
    );
  });

  it("normalizes Windows verbatim UNC prefix", () => {
    expect(formatDisplayPath("\\\\?\\UNC\\server\\share\\folder")).toBe(
      "\\\\server\\share\\folder",
    );
  });

  it("preserves standard paths unchanged", () => {
    expect(formatDisplayPath("D:\\Work\\Projects")).toBe("D:\\Work\\Projects");
    expect(formatDisplayPath("/tmp/sync")).toBe("/tmp/sync");
  });
});
