import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import "./App.css";
import { ConflictDialog } from "./components/conflicts/ConflictDialog";
import { HistoryView } from "./components/history/HistoryView";
import { PairsPanel } from "./components/pairs/PairsPanel";
import { RunQueuePanel } from "./components/run/RunQueuePanel";
import { UpdateNotification } from "./components/updates/UpdateNotification";
import { usePairsStore } from "./hooks/usePairsStore";
import { useRunStore } from "./hooks/useRunStore";
import { useSettingsStore } from "./hooks/useSettingsStore";
import { setPairFilter } from "./store/historyStore";
import { loadPairs, selectPair } from "./store/pairsStore";
import {
  cancelConflictResolution,
  confirmConflictResolutionAndRun,
  ensureActiveSyncRunsListener,
  ensureProgressListener,
  ensureWatchHealthListener,
  ensureWatchSkippedListener,
  isQueueActive,
  isRunExecuting,
  loadConflictPage,
  refreshStaleConflictPreview,
  setConflictResolution,
} from "./store/runStore";

const FolderSnifferView = lazy(() =>
  import("./components/sniffer/FolderSnifferView").then((m) => ({
    default: m.FolderSnifferView,
  })),
);
const DuplicatesView = lazy(() =>
  import("./components/duplicates/DuplicatesView").then((m) => ({
    default: m.DuplicatesView,
  })),
);
const SettingsView = lazy(() =>
  import("./components/settings/SettingsView").then((m) => ({
    default: m.SettingsView,
  })),
);

type AppView = "pairs" | "history" | "sniffer" | "duplicates" | "settings";

function RailIcon({ children }: { children: string }) {
  return (
    <span className="sf-rail-icon" aria-hidden="true">
      {children}
    </span>
  );
}

function AppStatusBar() {
  const pairs = usePairsStore((s) => s.pairs);
  const running = useRunStore(isRunExecuting);
  const runsByPair = useRunStore((s) => s.runsByPair);
  const activePairId = useRunStore((s) => s.activePairId);
  const activeKind = useRunStore((s) => s.activeKind);
  const backendActivePairIds = useRunStore((s) => s.backendActivePairIds);
  const watchHealth = useRunStore((s) => s.watchHealth);

  const activeRunEntry = Object.entries(runsByPair).find(
    ([, run]) => run.status === "running",
  );
  const activeRunPair = activeRunEntry
    ? pairs.find((p) => p.id === activeRunEntry[0])
    : undefined;
  const queuedCount = Object.values(runsByPair).filter(
    (run) => run.status === "queued",
  ).length;
  const watchingCount = pairs.filter(
    (p) =>
      p.enabled && p.watchEnabled && watchHealth[p.id]?.status !== "degraded",
  ).length;
  const pausedCount = pairs.filter(
    (p) =>
      p.enabled && p.watchEnabled && watchHealth[p.id]?.status === "degraded",
  ).length;

  const uiRunningPairId =
    activeKind === "sync" &&
    activePairId &&
    runsByPair[activePairId]?.status === "running"
      ? activePairId
      : null;
  const unownedBackendPairIds = backendActivePairIds.filter(
    (id) => id !== uiRunningPairId,
  );
  const firstBgPair = unownedBackendPairIds[0]
    ? pairs.find((p) => p.id === unownedBackendPairIds[0])
    : undefined;
  const retryingPair =
    activePairId && runsByPair[activePairId]?.status === "queued"
      ? pairs.find((p) => p.id === activePairId)
      : undefined;
  const bgSuffix =
    unownedBackendPairIds.length === 1
      ? ` · Syncing ${firstBgPair?.name ?? "folder pair"}`
      : unownedBackendPairIds.length > 1
        ? ` · ${unownedBackendPairIds.length} background syncs`
        : "";
  const isBusy = running || unownedBackendPairIds.length > 0;

  const statusSummary = running
    ? `Syncing ${activeRunPair?.name ?? "folder pair"}${queuedCount > 0 ? ` · ${queuedCount} queued` : ""}${bgSuffix}`
    : retryingPair
      ? `Waiting to retry ${retryingPair.name}${bgSuffix}`
      : unownedBackendPairIds.length === 1
        ? `Syncing ${firstBgPair?.name ?? "folder pair"}`
        : unownedBackendPairIds.length > 1
          ? `Syncing ${unownedBackendPairIds.length} pairs`
          : watchingCount > 0 || pausedCount > 0
            ? `Idle · Watch active on ${watchingCount} pair${watchingCount === 1 ? "" : "s"}${pausedCount > 0 ? ` (${pausedCount} paused)` : ""}`
            : "Idle · Ready";

  return (
    <footer className="sf-status-bar" role="status" aria-live="polite">
      <div className="sf-status-group">
        <span>
          <span
            className={isBusy ? "sf-status-dot busy" : "sf-status-dot"}
            aria-hidden="true"
          />
          {statusSummary}
        </span>
      </div>
      <div className="sf-status-group">
        <span>Tray ready</span>
      </div>
    </footer>
  );
}

function App() {
  const [view, setView] = useState<AppView>("pairs");
  const [reportRunId, setReportRunId] = useState<string>();
  const [openConflictPlan, setOpenConflictPlan] = useState<string>();
  const [snifferJump, setSnifferJump] = useState<{
    path: string;
    nonce: number;
  } | null>(null);
  const [duplicatesJump, setDuplicatesJump] = useState<{
    path: string;
    nonce: number;
  } | null>(null);
  const pairsNavRef = useRef<HTMLButtonElement>(null);

  const { theme } = useSettingsStore();
  const pairsCount = usePairsStore((s) => s.pairs.length);
  const selectedPairId = usePairsStore((s) => s.selectedId);
  const queueActive = useRunStore(isQueueActive);
  const pendingConflicts = useRunStore((s) => s.pendingConflicts);
  const conflictResolutions = useRunStore((s) => s.conflictResolutions);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  useEffect(() => {
    void loadPairs();
    void ensureWatchSkippedListener();
    void ensureWatchHealthListener();
    void ensureActiveSyncRunsListener();
    void ensureProgressListener();
  }, []);

  const openView = useCallback((next: AppView) => {
    setView(next);
  }, []);

  const uiKeepAlive = queueActive || pendingConflicts !== null;
  useEffect(() => {
    void invoke("set_ui_keep_alive", { active: uiKeepAlive }).catch(() => {});
  }, [uiKeepAlive]);

  useEffect(() => {
    let active = true;
    void invoke<boolean>("take_pending_open_updates")
      .then((open) => {
        if (active && open === true) openView("settings");
      })
      .catch(() => {
        // Non-Tauri web preview or unit test environment.
      });
    return () => {
      active = false;
    };
  }, [openView]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;

    void listen("tray://open-updates", () => {
      if (!disposed) openView("settings");
    })
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // Non-Tauri web preview or unit test environment.
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [openView]);

  const openRunReport = useCallback(
    (runId: string) => {
      setReportRunId(runId);
      openView("history");
    },
    [openView],
  );

  const openPairHistory = useCallback(
    (pairId: string) => {
      setReportRunId(undefined);
      setPairFilter(pairId);
      openView("history");
    },
    [openView],
  );

  const openSnifferPath = useCallback(
    (path: string) => {
      setSnifferJump({ path, nonce: Date.now() });
      openView("sniffer");
    },
    [openView],
  );

  const openDuplicatesPath = useCallback(
    (path: string) => {
      setDuplicatesJump({ path, nonce: Date.now() });
      openView("duplicates");
    },
    [openView],
  );

  const showPairForRefresh = useCallback(
    (pairId: string) => {
      if (selectedPairId !== pairId) selectPair(pairId);
      openView("pairs");
    },
    [openView, selectedPairId],
  );

  const handleQueueSelectPair = useCallback(
    (pairId: string) => {
      selectPair(pairId);
      openView("pairs");
    },
    [openView],
  );

  const focusPairsNav = useCallback(() => {
    pairsNavRef.current?.focus();
  }, []);

  const showConflict =
    pendingConflicts !== null &&
    (pendingConflicts.planId === openConflictPlan ||
      (view === "pairs" && selectedPairId === pendingConflicts.pair.id));

  return (
    <div className="app sf-app-shell">
      <div className="sf-app-body">
        <nav className="sf-nav-rail" aria-label="Main">
          <div className="sf-brand">
            <div className="sf-brand-mark" aria-hidden="true">
              SF
            </div>
            <div className="sf-brand-text">
              <div className="sf-brand-title-row">
                <h1>SyncForge</h1>
                {import.meta.env.DEV && (
                  <span className="dev-build-badge">DEV</span>
                )}
              </div>
              <span className="sf-brand-sub">Desktop sync</span>
            </div>
          </div>

          <div className="sf-rail-section">Sync</div>
          <button
            ref={pairsNavRef}
            type="button"
            className={view === "pairs" ? "sf-rail-btn active" : "sf-rail-btn"}
            aria-current={view === "pairs" ? "page" : undefined}
            title="Sync folder pairs"
            onClick={() => openView("pairs")}
          >
            <RailIcon>⇄</RailIcon>
            <span className="sf-rail-label">Folder pairs</span>
            {pairsCount > 0 && (
              <span className="sf-rail-badge">{pairsCount}</span>
            )}
          </button>
          <button
            type="button"
            className={
              view === "history" ? "sf-rail-btn active" : "sf-rail-btn"
            }
            aria-current={view === "history" ? "page" : undefined}
            title="Sync history"
            onClick={() => {
              setReportRunId(undefined);
              openView("history");
            }}
          >
            <RailIcon>◷</RailIcon>
            <span className="sf-rail-label">Sync history</span>
          </button>

          <div className="sf-rail-section">Tools</div>
          <button
            type="button"
            className={
              view === "sniffer" ? "sf-rail-btn active" : "sf-rail-btn"
            }
            aria-current={view === "sniffer" ? "page" : undefined}
            title="Folder sniffer"
            onClick={() => openView("sniffer")}
          >
            <RailIcon>◈</RailIcon>
            <span className="sf-rail-label">Folder sniffer</span>
          </button>
          <button
            type="button"
            className={
              view === "duplicates" ? "sf-rail-btn active" : "sf-rail-btn"
            }
            aria-current={view === "duplicates" ? "page" : undefined}
            title="Duplicates"
            onClick={() => openView("duplicates")}
          >
            <RailIcon>⊞</RailIcon>
            <span className="sf-rail-label">Duplicates</span>
          </button>

          <div className="sf-rail-spacer" />

          <button
            type="button"
            className={
              view === "settings" ? "sf-rail-btn active" : "sf-rail-btn"
            }
            aria-current={view === "settings" ? "page" : undefined}
            title="Settings"
            onClick={() => openView("settings")}
          >
            <RailIcon>⚙</RailIcon>
            <span className="sf-rail-label">Settings</span>
          </button>
        </nav>

        <main className="sf-workspace">
          <RunQueuePanel
            onResolveConflict={setOpenConflictPlan}
            onSelectPair={handleQueueSelectPair}
          />

          <div className="app-view" hidden={view !== "pairs"}>
            <PairsPanel
              active={view === "pairs"}
              externalShell
              onViewReport={openRunReport}
              onViewPairHistory={openPairHistory}
              onInspectInSniffer={openSnifferPath}
              onFindDuplicates={openDuplicatesPath}
            />
          </div>

          {view === "history" && (
            <div className="app-view">
              <HistoryView active initialRunId={reportRunId} />
            </div>
          )}

          {view === "sniffer" && (
            <div className="app-view">
              <Suspense fallback={null}>
                <FolderSnifferView externalTarget={snifferJump} />
              </Suspense>
            </div>
          )}

          {view === "duplicates" && (
            <div className="app-view">
              <Suspense fallback={null}>
                <DuplicatesView externalTarget={duplicatesJump} />
              </Suspense>
            </div>
          )}

          {view === "settings" && (
            <div className="app-view">
              <Suspense fallback={null}>
                <SettingsView />
              </Suspense>
            </div>
          )}
        </main>
      </div>

      <AppStatusBar />

      <UpdateNotification />

      {showConflict && pendingConflicts && (
        <ConflictDialog
          key={pendingConflicts.planId}
          conflicts={pendingConflicts.conflicts}
          resolutions={conflictResolutions}
          onChoose={setConflictResolution}
          onConfirm={() => void confirmConflictResolutionAndRun()}
          onCancel={cancelConflictResolution}
          page={Math.floor(pendingConflicts.cursor / 200) + 1}
          total={pendingConflicts.total}
          hasNextPage={pendingConflicts.nextCursor != null}
          hasPreviousPage={pendingConflicts.cursor > 0}
          loading={pendingConflicts.loading}
          onNextPage={() =>
            void loadConflictPage(pendingConflicts.nextCursor ?? 0)
          }
          onPreviousPage={() =>
            void loadConflictPage(Math.max(0, pendingConflicts.cursor - 200))
          }
          pageError={pendingConflicts.pageError}
          onRetryPage={() => {
            if (pendingConflicts.pageError) {
              void loadConflictPage(pendingConflicts.pageError.cursor);
            }
          }}
          onRefresh={() => {
            const pairId = refreshStaleConflictPreview();
            if (pairId) showPairForRefresh(pairId);
          }}
          onFocusFallback={focusPairsNav}
        />
      )}
    </div>
  );
}

export default App;
