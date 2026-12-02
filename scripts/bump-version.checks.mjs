import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { bumpVersionFiles, computeNextVersion } from "./bump-version.mjs";

function createFixture(version = "0.13.0", name = "syncforge") {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bump-version-test-"));
  fs.mkdirSync(path.join(dir, "src-tauri"), { recursive: true });
  fs.writeFileSync(
    path.join(dir, "package.json"),
    JSON.stringify({ name, version }, null, 2) + "\n",
  );
  fs.writeFileSync(
    path.join(dir, "src-tauri", "tauri.conf.json"),
    JSON.stringify({ productName: "SyncForge", version }, null, 2) + "\n",
  );
  fs.writeFileSync(
    path.join(dir, "src-tauri", "Cargo.toml"),
    `[package]\nname = "${name}"\nversion = "${version}"\nedition = "2021"\n`,
  );
  fs.writeFileSync(
    path.join(dir, "src-tauri", "Cargo.lock"),
    `[[package]]\nname = "other"\nversion = "${version}"\n\n[[package]]\nname = "${name}"\nversion = "${version}"\n`,
  );
  return dir;
}

test("computeNextVersion handles semver bumps and explicit targets", () => {
  assert.equal(computeNextVersion("0.13.0", "patch"), "0.13.1");
  assert.equal(computeNextVersion("0.13.0", "minor"), "0.14.0");
  assert.equal(computeNextVersion("0.13.0", "major"), "1.0.0");
  assert.equal(computeNextVersion("0.13.0", "v0.14.0-beta.1"), "0.14.0-beta.1");
  assert.throws(() => computeNextVersion("0.13.0", "not-a-version"));
});

test("bumpVersionFiles updates all four files and preserves unrelated lock entries", () => {
  const dir = createFixture("0.13.0", "syncforge");
  try {
    const dry = bumpVersionFiles(dir, "patch", { dryRun: true });
    assert.deepEqual(dry, {
      currentVersion: "0.13.0",
      nextVersion: "0.13.1",
      dryRun: true,
    });
    assert.equal(
      JSON.parse(fs.readFileSync(path.join(dir, "package.json"), "utf8"))
        .version,
      "0.13.0",
    );

    const applied = bumpVersionFiles(dir, "minor");
    assert.equal(applied.nextVersion, "0.14.0");

    assert.equal(
      JSON.parse(fs.readFileSync(path.join(dir, "package.json"), "utf8"))
        .version,
      "0.14.0",
    );
    assert.equal(
      JSON.parse(
        fs.readFileSync(path.join(dir, "src-tauri", "tauri.conf.json"), "utf8"),
      ).version,
      "0.14.0",
    );
    assert.match(
      fs.readFileSync(path.join(dir, "src-tauri", "Cargo.toml"), "utf8"),
      /version = "0\.14\.0"/,
    );
    const lock = fs.readFileSync(
      path.join(dir, "src-tauri", "Cargo.lock"),
      "utf8",
    );
    assert.match(lock, /name = "other"\nversion = "0\.13\.0"/);
    assert.match(lock, /name = "syncforge"\nversion = "0\.14\.0"/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("bumpVersionFiles refuses mismatched version sources", () => {
  const dir = createFixture("0.13.0", "syncforge");
  try {
    fs.writeFileSync(
      path.join(dir, "src-tauri", "tauri.conf.json"),
      JSON.stringify({ productName: "SyncForge", version: "0.12.9" }, null, 2) +
        "\n",
    );
    assert.throws(
      () => bumpVersionFiles(dir, "patch"),
      /out of sync before bumping/,
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
