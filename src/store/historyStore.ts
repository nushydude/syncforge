import * as historyApi from "../api/history";
import { createStore } from "../lib/createStore";
import { getErrorMessage } from "../lib/errorMessage";
import type { RunActionFilter, RunDetail, RunReport } from "../types";

export interface HistoryStoreState {
  runs: RunReport[];
  pairFilter: string | null;
  hideUnchanged: boolean;
  selectedRunId: string | null;
  actionFilter: RunActionFilter | null;
  detail: RunDetail | null;
  loading: boolean;
  detailLoading: boolean;
  detailPageLoading: boolean;
  pageCursor: number;
  pageError: string | null;
  failedPageCursor: number | null;
  error: string | null;
}

function emptyState(): HistoryStoreState {
  return {
    runs: [],
    pairFilter: null,
    hideUnchanged: true,
    selectedRunId: null,
    actionFilter: null,
    detail: null,
    loading: false,
    detailLoading: false,
    detailPageLoading: false,
    pageCursor: 0,
    pageError: null,
    failedPageCursor: null,
    error: null,
  };
}

const store = createStore<HistoryStoreState>(emptyState());

let historyLoadRequestId = 0;
let historyDetailRequestId = 0;

export const getHistoryState = store.getState;
export const subscribeHistory = store.subscribe;

export async function loadHistory(
  pairFilter?: string | null,
  hideUnchanged?: boolean,
): Promise<void> {
  const current = store.getState();
  const filter =
    pairFilter === undefined ? current.pairFilter : (pairFilter ?? null);
  const hide =
    hideUnchanged === undefined ? current.hideUnchanged : hideUnchanged;
  const requestId = ++historyLoadRequestId;
  historyDetailRequestId++;
  store.patchState({
    loading: true,
    error: null,
    pairFilter: filter,
    hideUnchanged: hide,
    selectedRunId: null,
    actionFilter: null,
    detail: null,
    detailLoading: false,
    detailPageLoading: false,
    pageCursor: 0,
    pageError: null,
    failedPageCursor: null,
  });
  store.emit();

  try {
    const runs = await historyApi.getHistory(filter, hide);
    if (requestId !== historyLoadRequestId) {
      return;
    }
    store.patchState({ runs, loading: false });
  } catch (e) {
    if (requestId !== historyLoadRequestId) {
      return;
    }
    const latest = store.getState();
    store.patchState({
      loading: false,
      error: latest.selectedRunId ? latest.error : getErrorMessage(e),
    });
  }
  store.emit();
}

export function setPairFilter(pairId: string | null): void {
  void loadHistory(pairId);
}

export function setHideUnchanged(hideUnchanged: boolean): void {
  void loadHistory(undefined, hideUnchanged);
}

export async function selectRun(
  runId: string,
  actionFilter: RunActionFilter | null = null,
): Promise<void> {
  const requestId = ++historyDetailRequestId;
  const current = store.getState();
  const previous = current.selectedRunId === runId ? current.detail : null;
  store.patchState({
    selectedRunId: runId,
    actionFilter,
    detailLoading: true,
    detailPageLoading: false,
    detail: previous ? { report: previous.report, items: [] } : null,
    pageCursor: 0,
    pageError: null,
    failedPageCursor: null,
    error: null,
  });
  store.emit();

  try {
    const detail = actionFilter
      ? await historyApi.getRunDetail(runId, 0, undefined, actionFilter)
      : await historyApi.getRunDetail(runId);
    if (requestId !== historyDetailRequestId) {
      return;
    }
    store.patchState({
      detail,
      detailLoading: false,
      error: detail ? null : "Run not found",
    });
  } catch (e) {
    if (requestId !== historyDetailRequestId) {
      return;
    }
    store.patchState({
      detailLoading: false,
      error: getErrorMessage(e),
    });
  }
  store.emit();
}

const PAGE_SIZE = 200;

async function loadRunItemsPage(cursor: number): Promise<void> {
  const current = store.getState();
  const detail = current.detail;
  const runId = current.selectedRunId;
  if (!detail || !runId || current.detailPageLoading) return;
  const requestId = historyDetailRequestId;
  const filter = current.actionFilter;
  store.patchState({
    detailPageLoading: true,
    pageError: null,
    failedPageCursor: null,
  });
  store.emit();
  try {
    const next = filter
      ? await historyApi.getRunDetail(runId, cursor, PAGE_SIZE, filter)
      : await historyApi.getRunDetail(runId, cursor, PAGE_SIZE);
    if (requestId !== historyDetailRequestId) return;
    if (!next) throw new Error("Run not found");
    store.patchState({
      detailPageLoading: false,
      detail: next,
      pageCursor: cursor,
    });
  } catch (e) {
    if (requestId !== historyDetailRequestId) return;
    store.patchState({
      detailPageLoading: false,
      failedPageCursor: cursor,
      pageError: getErrorMessage(e),
    });
  }
  store.emit();
}

export function loadMoreRunItems(): Promise<void> {
  const cursor = store.getState().detail?.nextCursor;
  return cursor == null ? Promise.resolve() : loadRunItemsPage(cursor);
}

export function retryRunItemsPage(): Promise<void> {
  const failedCursor = store.getState().failedPageCursor;
  return failedCursor == null
    ? Promise.resolve()
    : loadRunItemsPage(failedCursor);
}

export function loadPreviousRunItems(): Promise<void> {
  const pageCursor = store.getState().pageCursor;
  return pageCursor === 0
    ? Promise.resolve()
    : loadRunItemsPage(Math.max(0, pageCursor - PAGE_SIZE));
}

export function clearRunSelection(): void {
  historyDetailRequestId++;
  store.patchState({
    selectedRunId: null,
    actionFilter: null,
    detail: null,
    detailLoading: false,
    detailPageLoading: false,
    pageCursor: 0,
    pageError: null,
    failedPageCursor: null,
  });
  store.emit();
}

/** Test helper — reset module state between Vitest cases. */
export function resetHistoryStoreForTests(): void {
  historyLoadRequestId = 0;
  historyDetailRequestId = 0;
  store.setState(emptyState());
  store.emit();
}
