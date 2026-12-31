import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

import {
  addBacklogItem,
  listBacklogItems,
  updateBacklogStatus,
  validateBacklog,
} from "./backlog.mjs";

const __filename = fileURLToPath(import.meta.url);
const REPO = path.resolve(path.dirname(__filename), "..");
const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), "syncforge-backlog-"));

after(() => {
  fs.rmSync(tempRoot, { recursive: true, force: true });
});

function fixtureFile(name = "BACKLOG.md", content = null) {
  const filePath = path.join(tempRoot, name);
  const seed =
    content ??
    [
      "# Project Backlog",
      "",
      "## Active Backlog",
      "",
      "| ID | Priority | Category | Area | Effort | Status | Title | Ref / Notes |",
      "|---|---|---|---|---|---|---|---|",
      "| BL-001 | P1 | perf | ui | S | open | First item | note-1 |",
      "| BL-002 | P2 | cleanup | scripts | M | in-progress | Second item | note-2 |",
      "",
      "## Completed",
      "",
      "| ID | Priority | Category | Area | Effort | Status | Title | Closed / Notes |",
      "|---|---|---|---|---|---|---|---|",
      "| BL-005 | P3 | arch | sync-engine | L | done | Prior archived id | 2026-12-01 |",
      "",
    ].join("\n");
  fs.writeFileSync(filePath, seed, "utf8");
  return filePath;
}

test("repo BACKLOG.md validates cleanly via CLI", () => {
  const result = spawnSync(process.execPath, ["scripts/backlog.mjs", "check"], {
    cwd: REPO,
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr || result.stdout);
  assert.match(result.stdout, /Backlog OK \(\d+ active, \d+ completed\)/);
});

test("add allocates sequential max+1 ID across Active+Completed, escapes pipes, sorts by priority, and rejects invalid enums", () => {
  const file = fixtureFile("add.md");
  assert.throws(
    () =>
      addBacklogItem(file, {
        title: "Bad",
        priority: "P9",
        category: "perf",
        area: "ui",
        effort: "S",
      }),
    /Invalid priority/,
  );
  assert.throws(
    () =>
      addBacklogItem(file, {
        title: "Bad",
        priority: "P1",
        category: "unknown",
        area: "ui",
        effort: "S",
      }),
    /Invalid category/,
  );
  assert.throws(
    () =>
      addBacklogItem(file, {
        title: "Bad",
        priority: "P1",
        category: "perf",
        area: "nope",
        effort: "S",
      }),
    /Invalid area/,
  );
  assert.throws(
    () =>
      addBacklogItem(file, {
        title: "Bad",
        priority: "P1",
        category: "perf",
        area: "ui",
        effort: "XL",
      }),
    /Invalid effort/,
  );
  assert.throws(
    () =>
      addBacklogItem(file, {
        title: "Bad",
        priority: "P1",
        category: "perf",
        area: "ui",
        effort: "S",
        status: "done",
      }),
    /Invalid status/,
  );

  const created = addBacklogItem(file, {
    title: "Urgent A | B fix\nwith newline",
    priority: "P0",
    category: "bug",
    area: "sync-engine",
    effort: "S",
    ref: "a|b",
  });
  assert.equal(created.id, "BL-006");
  const active = listBacklogItems(file);
  assert.deepEqual(
    active.map((i) => i.id),
    ["BL-006", "BL-001", "BL-002"],
  );
  assert.equal(active[0].title, "Urgent A | B fix with newline");
  assert.equal(active[0].notes, "a|b");
  assert.equal(validateBacklog(fs.readFileSync(file, "utf8")).ok, true);
});

test("list filters by status, priority, category, area, effort, search, and emits JSON via CLI", () => {
  const file = fixtureFile("list.md");
  assert.deepEqual(
    listBacklogItems(file, { priority: "P1" }).map((i) => i.id),
    ["BL-001"],
  );
  assert.deepEqual(
    listBacklogItems(file, { category: "cleanup", area: "scripts" }).map(
      (i) => i.id,
    ),
    ["BL-002"],
  );
  assert.deepEqual(
    listBacklogItems(file, { effort: "S" }).map((i) => i.id),
    ["BL-001"],
  );
  assert.deepEqual(
    listBacklogItems(file, { status: "done" }).map((i) => i.id),
    ["BL-005"],
  );
  assert.deepEqual(
    listBacklogItems(file, { status: "all", search: "archived" }).map(
      (i) => i.id,
    ),
    ["BL-005"],
  );

  const cli = spawnSync(
    process.execPath,
    [
      "scripts/backlog.mjs",
      "--file",
      file,
      "list",
      "--status",
      "all",
      "--priority",
      "P3",
      "--json",
    ],
    { cwd: REPO, encoding: "utf8" },
  );
  assert.equal(cli.status, 0, cli.stderr);
  const parsed = JSON.parse(cli.stdout);
  assert.equal(parsed.length, 1);
  assert.equal(parsed[0].id, "BL-005");
});

test("status moves items between Active and Completed cleanly and records close date and note", () => {
  const file = fixtureFile("status.md");
  const closed = updateBacklogStatus(file, "bl-001", "done", {
    note: "Fixed in abc123",
    today: "2026-12-16",
  });
  assert.equal(closed.id, "BL-001");
  assert.equal(closed.status, "done");
  assert.equal(closed.notes, "2026-12-16: Fixed in abc123");
  assert.deepEqual(
    listBacklogItems(file).map((i) => i.id),
    ["BL-002"],
  );
  assert.deepEqual(
    listBacklogItems(file, { status: "done" }).map((i) => i.id),
    ["BL-001", "BL-005"],
  );

  const reopened = updateBacklogStatus(file, "BL-001", "in-progress", {
    note: "Reopened",
  });
  assert.equal(reopened.status, "in-progress");
  assert.equal(reopened.notes, "Reopened");
  assert.deepEqual(
    listBacklogItems(file).map((i) => i.id),
    ["BL-001", "BL-002"],
  );
  assert.equal(validateBacklog(fs.readFileSync(file, "utf8")).ok, true);
});

test("validateBacklog rejects duplicate IDs, invalid enums, wrong column counts, missing sections, and closed statuses in Active Backlog", () => {
  const dup = fixtureFile(
    "dup.md",
    [
      "## Active Backlog",
      "",
      "| ID | Priority | Category | Area | Effort | Status | Title | Ref / Notes |",
      "|---|---|---|---|---|---|---|---|",
      "| BL-001 | P1 | perf | ui | S | done | Closed in active | - |",
      "| BL-001 | P9 | badcat | badarea | XL | open | Dup and bad enums | - |",
      "| BL-002 | P1 | perf | ui |",
      "",
      "## Completed",
      "",
      "| ID | Priority | Category | Area | Effort | Status | Title | Closed / Notes |",
      "|---|---|---|---|---|---|---|---|",
    ].join("\n"),
  );
  const res = validateBacklog(fs.readFileSync(dup, "utf8"));
  assert.equal(res.ok, false);
  assert.ok(
    res.errors.some((e) => /not allowed in "## Active Backlog"/.test(e)),
  );
  assert.ok(res.errors.some((e) => /duplicate ID "BL-001"/.test(e)));
  assert.ok(res.errors.some((e) => /invalid priority "P9"/.test(e)));
  assert.ok(res.errors.some((e) => /invalid category "badcat"/.test(e)));
  assert.ok(res.errors.some((e) => /invalid area "badarea"/.test(e)));
  assert.ok(res.errors.some((e) => /invalid effort "XL"/.test(e)));
  assert.ok(res.errors.some((e) => /expected 8 columns, got 4/.test(e)));

  const missingSection = validateBacklog("## Active Backlog\n");
  assert.equal(missingSection.ok, false);
  assert.ok(
    missingSection.errors.some((e) =>
      /Missing required section "## Completed"/.test(e),
    ),
  );
});

test("prettier-padded empty tables with 2-dash ID separators parse, validate, and update cleanly", () => {
  const file = fixtureFile(
    "prettier.md",
    [
      "# Project Backlog",
      "",
      "## Active Backlog",
      "",
      "| ID | Priority | Category | Area | Effort | Status | Title | Ref / Notes |",
      "| -- | -------- | -------- | ---- | ------ | ------ | ----- | ----------- |",
      "",
      "## Completed",
      "",
      "| ID | Priority | Category | Area | Effort | Status | Title | Closed / Notes |",
      "| -- | -------- | -------- | ---- | ------ | ------ | ----- | -------------- |",
      "",
    ].join("\n"),
  );

  assert.equal(validateBacklog(fs.readFileSync(file, "utf8")).ok, true);
  const created = addBacklogItem(file, {
    title: "Add folder filter preset",
    priority: "P2",
    category: "feature",
    area: "pairs",
    effort: "S",
    ref: "src/components/pairs/FilterEditor.tsx",
  });
  assert.equal(created.id, "BL-001");
  assert.equal(listBacklogItems(file).length, 1);

  const closed = updateBacklogStatus(file, "BL-001", "done", {
    note: "Shipped",
    today: "2026-12-17",
  });
  assert.equal(closed.status, "done");
  assert.equal(listBacklogItems(file).length, 0);
  assert.equal(listBacklogItems(file, { status: "done" }).length, 1);
  assert.equal(validateBacklog(fs.readFileSync(file, "utf8")).ok, true);
});
