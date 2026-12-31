import { describe, expect, it } from "vitest";
import { classifyPathChange, pathChangeKindLabel } from "../lib/conflictPolicy";
import type { FileEntry } from "../types";

function file(path: string, size: number, modifiedSecs: number): FileEntry {
  return { relativePath: path, size, modifiedSecs, isDir: false };
}

describe("conflictPolicy", () => {
  it("detects equal entries as in sync", () => {
    const a = file("a.txt", 1, 1);
    expect(classifyPathChange(a, { ...a }, undefined)).toBe("inSync");
    expect(classifyPathChange(a, file("a.txt", 2, 1), undefined)).toBe(
      "bothChanged",
    );
  });

  it("classifies new file without snapshot", () => {
    expect(classifyPathChange(file("n.txt", 1, 1), undefined, undefined)).toBe(
      "newOnLeft",
    );
    expect(classifyPathChange(undefined, file("n.txt", 1, 1), undefined)).toBe(
      "newOnRight",
    );
  });

  it("classifies delete vs new using snapshot", () => {
    const snap = file("gone.txt", 1, 1);
    expect(classifyPathChange(file("gone.txt", 1, 1), undefined, snap)).toBe(
      "deletedOnRight",
    );
    expect(classifyPathChange(undefined, file("gone.txt", 1, 1), snap)).toBe(
      "deletedOnLeft",
    );
    expect(
      classifyPathChange(file("new.txt", 2, 2), undefined, undefined),
    ).toBe("newOnLeft");
  });

  it("classifies true conflict when both sides changed", () => {
    const snap = file("both.txt", 1, 1);
    expect(
      classifyPathChange(
        file("both.txt", 10, 10),
        file("both.txt", 20, 20),
        snap,
      ),
    ).toBe("bothChanged");
    expect(pathChangeKindLabel("bothChanged")).toBe("Conflict");
  });
});
