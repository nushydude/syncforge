import { spawnSync } from "node:child_process";
import {
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  realpathSync,
  rmSync,
  rmdirSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repo = fileURLToPath(new URL("../", import.meta.url));
const scratch = join(realpathSync(tmpdir()), "syncforge-build-output");
const scripts = new Set(["ci:local", "ci:rust", "perf:small", "perf:medium"]);

function directory(path) {
  const entry = lstatSync(path, { throwIfNoEntry: false });
  if (!entry) return false;
  if (!entry.isDirectory() || entry.isSymbolicLink()) {
    throw new Error(`Expected a directory without links: ${path}`);
  }
  return true;
}

function logicalBytes(path) {
  const stack = [path];
  let bytes = 0;
  while (stack.length) {
    const parent = stack.pop();
    for (const name of readdirSync(parent)) {
      const child = join(parent, name);
      const entry = lstatSync(child, { throwIfNoEntry: false });
      if (entry?.isDirectory()) stack.push(child);
      else if (entry?.isFile()) bytes += entry.size;
    }
  }
  return bytes;
}

function report(path) {
  if (directory(path)) {
    console.log(`${(logicalBytes(path) / 2 ** 30).toFixed(2)} GiB  ${path}`);
  }
}

function preview() {
  console.log("Checkout build output (preview only):");
  for (const relative of [
    "src-tauri/target",
    "dist",
    "dist-ssr",
    "node_modules/.vite",
  ]) {
    report(join(repo, relative));
  }
  console.log("Disposable Cargo output (may include runs still in progress):");
  if (directory(scratch)) {
    for (const entry of readdirSync(scratch, { withFileTypes: true })) {
      if (entry.isDirectory() && /^run-[a-zA-Z0-9]+$/.test(entry.name)) {
        report(join(scratch, entry.name, "target"));
      }
    }
  }
  console.log("Registered Git worktrees (review before removal):");
  const worktrees = spawnSync("git", ["worktree", "list", "--porcelain"], {
    cwd: repo,
    stdio: "inherit",
  });
  if (worktrees.error) throw worktrees.error;
  process.exitCode = worktrees.status ?? 1;
}

function run(script, args) {
  if (!scripts.has(script))
    throw new Error("Choose ci:local, ci:rust, perf:small, or perf:medium.");
  const pnpm = process.env.npm_execpath;
  if (!pnpm)
    throw new Error("Start this command with pnpm run validate:disposable.");

  mkdirSync(scratch, { recursive: true });
  directory(scratch);
  const runPath = mkdtempSync(join(scratch, "run-"));
  const target = join(runPath, "target");
  mkdirSync(target);
  const createdTarget = lstatSync(target, { bigint: true });
  console.log(`Disposable Cargo target: ${target}`);
  const pnpmArgs = ["run", script, ...args];
  const ext = extname(pnpm).toLowerCase();
  const isNodeScript = ext === ".js" || ext === ".cjs" || ext === ".mjs";
  const isCmdShim = !isNodeScript && (ext === ".cmd" || ext === ".bat");
  const quoteCmd = (value) => `"${String(value).replace(/"/g, '""')}"`;
  const executable = isNodeScript
    ? process.execPath
    : isCmdShim
      ? process.env.ComSpec || "cmd.exe"
      : pnpm;
  const spawnArgs = isNodeScript
    ? [pnpm, ...pnpmArgs]
    : isCmdShim
      ? ["/d", "/s", "/c", `"${[pnpm, ...pnpmArgs].map(quoteCmd).join(" ")}"`]
      : pnpmArgs;
  const result = spawnSync(executable, spawnArgs, {
    cwd: repo,
    env: { ...process.env, CARGO_TARGET_DIR: target },
    stdio: "inherit",
    windowsVerbatimArguments: isCmdShim,
  });
  if (result.status !== 0) {
    console.error(
      result.error ??
        `Validation ended with ${result.signal ?? result.status}.`,
    );
    console.error("Build output retained:");
    report(target);
    process.exitCode = result.status ?? 1;
    return;
  }
  if (realpathSync(scratch) !== scratch || realpathSync(runPath) !== runPath) {
    throw new Error(`Disposable directory changed: ${runPath}`);
  }
  if (directory(target)) {
    const current = lstatSync(target, { bigint: true });
    if (
      createdTarget.dev !== current.dev ||
      createdTarget.ino !== current.ino
    ) {
      throw new Error(`Disposable target changed: ${target}`);
    }
    rmSync(target, { recursive: true, maxRetries: 2 });
  }
  if (readdirSync(runPath).length === 0) rmdirSync(runPath);
  console.log(`Cleared disposable Cargo output: ${target}`);
}

const [mode, script, ...args] = process.argv.slice(2);
if (mode === "preview" && !script) preview();
else if (mode === "run") run(script, args);
else
  throw new Error(
    "Use pnpm run clean:preview or pnpm run validate:disposable.",
  );
