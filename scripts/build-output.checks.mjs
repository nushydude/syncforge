import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

test("disposable validation only clears the successful run's Cargo target", (t) => {
  const fixture = mkdtempSync(join(tmpdir(), "syncforge-output-test-"));
  t.after(() => rmSync(fixture, { recursive: true, force: true }));
  const git = spawnSync("git", ["init", "--quiet", fixture], {
    encoding: "utf8",
  });
  assert.equal(git.status, 0, git.stderr);
  const scriptDir = join(fixture, "scripts");
  mkdirSync(scriptDir);
  const wrapper = join(scriptDir, "build-output.mjs");
  cpSync(new URL("./build-output.mjs", import.meta.url), wrapper);
  const devTarget = join(fixture, "src-tauri", "target");
  mkdirSync(devTarget, { recursive: true });
  const sentinel = join(devTarget, "operator-notes.txt");
  writeFileSync(sentinel, "keep");
  const existingTarget = join(fixture, "custom-target");
  mkdirSync(existingTarget);
  const launcher = join(fixture, "pnpm.mjs");
  writeFileSync(
    launcher,
    `import { symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
const target = process.env.CARGO_TARGET_DIR;
writeFileSync(join(target, "compiled.bin"), process.argv.slice(2).join(" "));
symlinkSync(process.env.TEST_PROTECTED_DIR, join(target, "external"), "junction");
writeFileSync(join(dirname(target), "evidence.txt"), "keep");
process.exit(process.env.TEST_BUILD_STATUS);`,
  );

  function invoke(args, status = 0) {
    return spawnSync(process.execPath, [wrapper, ...args], {
      encoding: "utf8",
      env: {
        ...process.env,
        TMPDIR: fixture,
        TMP: fixture,
        TEMP: fixture,
        CARGO_TARGET_DIR: existingTarget,
        npm_execpath: launcher,
        TEST_BUILD_STATUS: String(status),
        TEST_PROTECTED_DIR: devTarget,
      },
    });
  }

  const failed = invoke(["run", "perf:small", "--enforce-budgets"], 7);
  assert.equal(failed.status, 7, failed.stderr);
  const failedTarget = /^Disposable Cargo target: (.+)$/m.exec(
    failed.stdout,
  )[1];
  assert.equal(
    readFileSync(join(failedTarget, "compiled.bin"), "utf8"),
    "run perf:small --enforce-budgets",
  );

  const success = invoke(["run", "ci:local"]);
  assert.equal(success.status, 0, success.stderr);
  const successTarget = /^Disposable Cargo target: (.+)$/m.exec(
    success.stdout,
  )[1];
  assert.ok(!existsSync(successTarget));
  assert.ok(existsSync(join(successTarget, "..", "evidence.txt")));
  assert.ok(existsSync(existingTarget));
  assert.ok(existsSync(failedTarget));

  const preview = invoke(["preview"]);
  assert.equal(preview.status, 0, preview.stderr);
  assert.ok(preview.stdout.includes(failedTarget));
  assert.ok(preview.stdout.includes(devTarget));
  assert.match(preview.stdout, /^worktree /m);
  assert.equal(readFileSync(sentinel, "utf8"), "keep");
});
