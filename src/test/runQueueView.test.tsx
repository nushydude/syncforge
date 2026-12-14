import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import * as pairsApi from "../api/pairs";
import * as runApi from "../api/run";
import * as historyApi from "../api/history";
import * as previewApi from "../api/preview";
import {
  resetHistoryStoreForTests,
  setPairFilter,
} from "../store/historyStore";
import { PairsPanel } from "../components/pairs/PairsPanel";
import { resetPairsStoreForTests } from "../store/pairsStore";
import { getRunState, resetRunStoreForTests } from "../store/runStore";
import {
  resetSettingsForTests,
  updateAppSettings,
} from "../store/settingsStore";
import type { FolderPair } from "../types";

vi.mock("../api/pairs", () => ({
  listPairs: vi.fn(),
  getWatchHealth: vi.fn().mockResolvedValue([]),
  getLastSyncedAtByPair: vi.fn().mockResolvedValue({}),
  savePair: vi.fn(),
  deletePair: vi.fn(),
  setSchedule: vi.fn(),
  pickFolder: vi.fn(),
  pathExists: vi.fn().mockResolvedValue(true),
  pathsEqual: vi.fn().mockResolvedValue(false),
}));

vi.mock("../api/preview", () => ({
  previewPair: vi.fn(),
  getPreviewActions: vi.fn(),
  getPreviewConflicts: vi.fn(),
}));

vi.mock("../api/run", () => ({
  runPair: vi.fn(),
  cancelRun: vi.fn(),
  getActiveSyncRuns: vi.fn().mockResolvedValue([]),
}));

vi.mock("../api/history", () => ({
  getHistory: vi.fn().mockResolvedValue([]),
  getRunDetail: vi.fn(),
}));

const basePair: FolderPair = {
  id: "pair-1",
  name: "Docs",
  leftPath: "C:\\left",
  rightPath: "D:\\right",
  mode: "echo",
  filters: { include: [], exclude: [] },
  conflictPolicy: "newerWins",
  enabled: true,
  continueOnError: true,
  watchEnabled: false,
  scheduleEnabled: false,
  scheduleCron: null,
  createdAt: 1,
  updatedAt: 2,
};

const photosPair: FolderPair = { ...basePair, id: "pair-2", name: "Photos" };

describe("sync queue view", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetRunStoreForTests();
    resetPairsStoreForTests();
    resetHistoryStoreForTests();
    resetSettingsForTests();
    updateAppSettings({ confirmBeforeRun: false });
    vi.mocked(pairsApi.listPairs).mockResolvedValue([basePair, photosPair]);
    vi.mocked(pairsApi.getWatchHealth).mockResolvedValue([]);
    vi.mocked(runApi.runPair).mockImplementation(() => new Promise(() => {}));
  });

  it("shows the degraded Watch pair while a healthy pair remains watching", async () => {
    vi.mocked(pairsApi.listPairs).mockResolvedValue([
      { ...basePair, watchEnabled: true },
      { ...photosPair, watchEnabled: true },
    ]);
    vi.mocked(pairsApi.getWatchHealth).mockResolvedValue([
      {
        pairId: basePair.id,
        status: "degraded",
        issues: ["Right folder is unavailable."],
      },
      { pairId: photosPair.id, status: "watching", issues: [] },
    ]);
    render(<PairsPanel />);
    expect(
      await screen.findByText("Watch paused for Docs"),
    ).toBeInTheDocument();
    expect(
      screen.getByText("Right folder is unavailable."),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /^Photos/ }));
    expect(
      screen.getByText("Watching", { selector: "dd" }),
    ).toBeInTheDocument();
  });

  it("associates a rejected draft's root error with both folder fields", async () => {
    vi.mocked(runApi.runPair).mockRejectedValueOnce(
      "Invalid folder pair: one folder is inside the other.",
    );

    render(<PairsPanel />);
    fireEvent.click(await screen.findByRole("button", { name: /^Docs/ }));
    fireEvent.click(screen.getByRole("button", { name: "Edit pair" }));
    const leftFolder = screen.getByPlaceholderText("C:\\Users\\you\\Documents");
    const rightFolder = screen.getByPlaceholderText("D:\\Backup\\Documents");
    fireEvent.change(rightFolder, { target: { value: "C:\\left\\Backup" } });
    fireEvent.click(screen.getByRole("button", { name: "Run sync" }));

    const message = await screen.findByText(
      "Invalid folder pair: one folder is inside the other.",
    );
    expect(message).toHaveAttribute("role", "alert");
    expect(leftFolder).toHaveAccessibleDescription(message.textContent!);
    expect(rightFolder).toHaveAccessibleDescription(message.textContent!);
    fireEvent.change(rightFolder, { target: { value: "D:\\Separate" } });
    expect(rightFolder).not.toHaveAttribute("aria-describedby");
  });

  it("opens the pending conflict from History and restores workspace focus on Escape", async () => {
    const pair = {
      ...basePair,
      mode: "synchronize" as const,
      conflictPolicy: "ask" as const,
    };
    const entry = {
      relativePath: "both.txt",
      size: 4,
      modifiedSecs: 2,
      isDir: false,
    };
    let finishPreview!: (
      plan: Awaited<ReturnType<typeof previewApi.previewPair>>,
    ) => void;
    vi.mocked(pairsApi.listPairs).mockResolvedValue([pair]);
    vi.mocked(previewApi.previewPair).mockImplementationOnce(
      () => new Promise((resolve) => (finishPreview = resolve)),
    );

    render(<PairsPanel />);
    fireEvent.click(await screen.findByRole("button", { name: /^Docs/ }));
    fireEvent.click(screen.getByRole("button", { name: "Run sync" }));
    const historyTab = screen.getByRole("tab", { name: "Sync history" });
    fireEvent.click(historyTab);
    finishPreview({
      pairId: pair.id,
      planId: "history-conflict",
      scannedLeft: 1,
      scannedRight: 1,
      actions: [
        { kind: "conflict", path: "both.txt", left: entry, right: entry },
      ],
    });

    const resolve = await screen.findByRole("button", { name: "Resolve" });
    expect(screen.queryByRole("dialog")).toBeNull();
    resolve.focus();
    fireEvent.click(resolve);
    const dialog = await screen.findByRole("dialog", {
      name: "Resolve conflicts",
    });
    await waitFor(() =>
      expect(screen.getByRole("radio", { name: "Use left" })).toHaveFocus(),
    );
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(historyTab).toHaveFocus();
    expect(runApi.runPair).not.toHaveBeenCalled();
  });

  it("stops a reviewed queued run when its pair draft changes", async () => {
    let finishFirst!: (
      report: Awaited<ReturnType<typeof runApi.runPair>>,
    ) => void;
    vi.mocked(runApi.runPair).mockImplementationOnce(
      () => new Promise((resolve) => (finishFirst = resolve)),
    );
    vi.mocked(previewApi.previewPair).mockResolvedValueOnce({
      pairId: photosPair.id,
      planId: "reviewed-photos",
      scannedLeft: 0,
      scannedRight: 1,
      actions: [{ kind: "deleteRight", path: "old.jpg" }],
    });

    render(<PairsPanel />);
    fireEvent.click(await screen.findByRole("button", { name: /^Photos/ }));
    fireEvent.click(screen.getByRole("button", { name: "Preview sync" }));
    await screen.findByRole("button", { name: "View results" });
    fireEvent.click(screen.getByRole("button", { name: /^Docs/ }));
    fireEvent.click(screen.getByRole("button", { name: "Run sync" }));
    await waitFor(() => expect(runApi.runPair).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: /^Photos/ }));
    fireEvent.click(screen.getByRole("button", { name: "Edit pair" }));
    fireEvent.click(screen.getByRole("button", { name: "Run sync" }));
    fireEvent.change(screen.getByPlaceholderText("D:\\Backup\\Documents"), {
      target: { value: "D:\\Other" },
    });
    finishFirst({
      runId: "first",
      pairId: basePair.id,
      startedAt: 1,
      finishedAt: 2,
      status: "completed",
      filesCopied: 0,
      filesDeleted: 0,
      bytesTransferred: 0,
      errors: [],
    });

    await screen.findByText(
      "Preview needs refreshing: the pair changed after this run was queued.",
    );
    expect(runApi.runPair).toHaveBeenCalledTimes(1);
    expect(
      screen.getByRole("button", { name: "Refresh preview" }),
    ).toBeEnabled();
    expect(screen.getByRole("button", { name: "Run sync" })).toBeDisabled();
  });

  it("shows a run that continues past a file error as completed with errors", async () => {
    const report = {
      runId: "run-with-errors",
      pairId: basePair.id,
      startedAt: 1,
      finishedAt: 2,
      status: "completedWithErrors" as const,
      filesCopied: 3,
      filesDeleted: 0,
      bytesTransferred: 2048,
      errors: ["locked.txt: Access is denied."],
    };
    vi.mocked(runApi.runPair).mockResolvedValue(report);
    vi.mocked(historyApi.getRunDetail)
      .mockResolvedValueOnce({
        report,
        items: [
          {
            id: "folder",
            runId: report.runId,
            path: "folder",
            action: "createDirRight",
            status: "completed",
          },
          ...[1, 2, 3].map((n) => ({
            id: `file-${n}`,
            runId: report.runId,
            path: `folder/file-${n}`,
            action: "copyLeftToRight",
            status: "completed",
          })),
        ],
      })
      .mockResolvedValueOnce({ report, items: [] });
    setPairFilter(photosPair.id);

    render(<PairsPanel />);
    fireEvent.click(await screen.findByRole("button", { name: /^Docs/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));
    expect(
      await screen.findByRole("heading", { name: "Completed with errors" }),
    ).toBeInTheDocument();
    expect(screen.getByText("Done with errors")).toBeInTheDocument();
    expect(screen.getByText(/Copied 3 .* 1 error/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "View run report" }));
    expect(screen.getByRole("tab", { name: "Sync history" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    expect(await screen.findByText(report.errors[0])).toBeInTheDocument();
    expect(screen.getByText(/Summary: 3 file change/)).toBeInTheDocument();
    expect(historyApi.getRunDetail).toHaveBeenCalledWith(report.runId);
    expect(screen.getByRole("combobox", { name: "Pair" })).toHaveValue(
      photosPair.id,
    );
    fireEvent.change(screen.getByRole("combobox", { name: "Action" }), {
      target: { value: "deletions" },
    });
    expect(
      await screen.findByText("No items match this action."),
    ).toBeInTheDocument();
    expect(screen.getByText(/Summary: 3 file change/)).toBeInTheDocument();
    expect(historyApi.getRunDetail).toHaveBeenLastCalledWith(
      report.runId,
      0,
      undefined,
      "deletions",
    );
  });

  it("queues a second pair while the first one runs", async () => {
    render(<PairsPanel />);
    await screen.findByRole("button", { name: /Docs/ });

    fireEvent.click(screen.getByRole("button", { name: /^Docs/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));

    // Selecting another pair mid-run is allowed, and queues independently.
    fireEvent.click(screen.getByRole("button", { name: /^Photos/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));

    await waitFor(() => {
      expect(getRunState().queue.map((j) => j.pairId)).toEqual(["pair-2"]);
    });
    expect(getRunState().activePairId).toBe("pair-1");
    expect(runApi.runPair).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText("Work queue")).toBeInTheDocument();
    expect(screen.getByText("1 running · 1 waiting")).toBeInTheDocument();
  });

  it("queues a scan behind a running sync instead of scanning in parallel", async () => {
    const previewApi = await import("../api/preview");
    vi.mocked(previewApi.previewPair).mockImplementation(
      () => new Promise(() => {}),
    );

    render(<PairsPanel />);
    await screen.findByRole("button", { name: /^Docs/ });

    fireEvent.click(screen.getByRole("button", { name: /^Docs/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));

    fireEvent.click(screen.getByRole("button", { name: /^Photos/ }));
    fireEvent.click(
      await screen.findByRole("button", { name: "Preview sync" }),
    );

    await waitFor(() => {
      expect(getRunState().queue).toHaveLength(1);
    });
    expect(getRunState().queue[0]).toMatchObject({
      pairId: "pair-2",
      kind: "preview",
    });
    // The sync owns the disk; the scan has not started.
    expect(previewApi.previewPair).not.toHaveBeenCalled();
    expect(
      await screen.findByText(/Waiting to scan .Photos./),
    ).toBeInTheDocument();
  });

  it("reports identical folders without a results button", async () => {
    const previewApi = await import("../api/preview");
    vi.mocked(previewApi.previewPair).mockResolvedValue({
      pairId: "pair-1",
      planId: "plan-1",
      scannedLeft: 12,
      scannedRight: 12,
      actions: [],
      actionCount: 0,
      scanWarnings: [],
    });

    render(<PairsPanel />);
    await screen.findAllByRole("button", { name: /^Docs/ });
    fireEvent.click(screen.getAllByRole("button", { name: /^Docs/ })[0]);
    fireEvent.click(
      await screen.findByRole("button", { name: "Preview sync" }),
    );

    expect(await screen.findByText("Nothing to sync")).toBeInTheDocument();
    expect(
      screen.getByText("Both folders are already identical."),
    ).toBeInTheDocument();
    // Nothing to page through, so no dead-end click.
    expect(
      screen.queryByRole("button", { name: "View results" }),
    ).not.toBeInTheDocument();
  });

  it("still offers results when a clean scan produced warnings", async () => {
    const previewApi = await import("../api/preview");
    vi.mocked(previewApi.previewPair).mockResolvedValue({
      pairId: "pair-1",
      planId: "plan-1",
      scannedLeft: 12,
      scannedRight: 12,
      actions: [],
      actionCount: 0,
      scanWarnings: ["locked.txt: metadata unavailable"],
    });

    render(<PairsPanel />);
    await screen.findAllByRole("button", { name: /^Docs/ });
    fireEvent.click(screen.getAllByRole("button", { name: /^Docs/ })[0]);
    fireEvent.click(
      await screen.findByRole("button", { name: "Preview sync" }),
    );

    expect(
      await screen.findByRole("button", { name: "View results" }),
    ).toBeInTheDocument();
  });

  it("shows run status above the pair details grid", async () => {
    const { container } = render(<PairsPanel />);
    await screen.findByRole("button", { name: /^Docs/ });
    fireEvent.click(screen.getByRole("button", { name: /^Docs/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));

    const details = container.querySelector(".pair-details");
    const progress = container.querySelector(".run-progress");
    const grid = container.querySelector(".pair-details-grid");
    expect(details).toBeTruthy();
    expect(progress).toBeTruthy();
    expect(grid).toBeTruthy();
    // DOCUMENT_POSITION_FOLLOWING === 4: the grid comes after the progress card.
    expect(
      progress!.compareDocumentPosition(grid!) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("keeps each pair's run result on its own pair", async () => {
    vi.mocked(runApi.runPair).mockResolvedValue({
      runId: "run-1",
      pairId: "pair-1",
      startedAt: 1,
      finishedAt: 2,
      status: "completed",
      filesCopied: 3,
      filesDeleted: 0,
      bytesTransferred: 2048,
      errors: [],
    });

    render(<PairsPanel />);
    await screen.findAllByRole("button", { name: /^Docs/ });
    fireEvent.click(screen.getAllByRole("button", { name: /^Docs/ })[0]);
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));

    await screen.findByText(/Copied 3/);

    // Switching pairs must not carry the first pair's report over.
    fireEvent.click(screen.getByRole("button", { name: /^Photos/ }));
    expect(screen.queryByText(/Copied 3/)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /^Docs/ }));
    expect(screen.getByText(/Copied 3/)).toBeInTheDocument();
  });

  it("shows a backend-active sync in the queue and cancels it", async () => {
    vi.mocked(runApi.getActiveSyncRuns).mockResolvedValue(["pair-1"]);
    vi.mocked(runApi.cancelRun).mockResolvedValue(undefined);

    render(<PairsPanel />);
    await screen.findAllByRole("button", { name: /^Docs/ });
    fireEvent.click(screen.getAllByRole("button", { name: /^Docs/ })[0]);

    expect(await screen.findByLabelText("Work queue")).toBeInTheDocument();
    expect(
      screen.getAllByRole("button", { name: "Cancel" }).length,
    ).toBeGreaterThan(0);

    fireEvent.click(screen.getAllByRole("button", { name: "Cancel" })[0]);
    await waitFor(() =>
      expect(runApi.cancelRun).toHaveBeenCalledWith("pair-1"),
    );
  });

  it("renders live scanning message and path from sync://progress in queue and progress views", async () => {
    const handlers: Record<string, (event: { payload: unknown }) => void> = {};
    vi.mocked(listen).mockImplementation((event, handler) => {
      handlers[event] = handler as (event: { payload: unknown }) => void;
      return Promise.resolve(() => {
        delete handlers[event];
      });
    });

    render(<PairsPanel />);
    await screen.findAllByRole("button", { name: /^Docs/ });
    fireEvent.click(screen.getAllByRole("button", { name: /^Docs/ })[0]);
    fireEvent.click(await screen.findByRole("button", { name: "Run sync" }));

    await waitFor(() => expect(handlers["sync://progress"]).toBeDefined());
    act(() => {
      handlers["sync://progress"]({
        payload: {
          runId: "run-live-1",
          pairId: "pair-1",
          phase: "scanning",
          current: 0,
          total: 0,
          path: "Projects/archive.zip",
          message: "Scanning left folder (12,400 entries)",
        },
      });
    });

    expect(
      await screen.findAllByText("Scanning left folder (12,400 entries)"),
    ).toHaveLength(2);
    expect(screen.getByText("Projects/archive.zip")).toBeInTheDocument();
  });
});
