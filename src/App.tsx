import { invoke } from "@tauri-apps/api/core";
import {
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import "./App.css";
import { AppDialogHost } from "./components/common/AppDialogHost";
import { RunConflictDialog } from "./components/conflicts/RunConflictDialog";
import { HistoryView } from "./components/history/HistoryView";
import { PairsPanel } from "./components/pairs/PairsPanel";
import { RunQueuePanel } from "./components/run/RunQueuePanel";
import { UpdateNotification } from "./components/updates/UpdateNotification";
import { selectPairsList, usePairsStore } from "./hooks/usePairsStore";
import { useRunStore } from "./hooks/useRunStore";
import { useSettingsStore } from "./hooks/useSettingsStore";
import { subscribeTauriEvent } from "./lib/tauriEvents";
import { setPairFilter } from "./store/historyStore";
import { loadPairs, selectPair } from "./store/pairsStore";
import { applyThemeDocument } from "./store/settingsStore";
import {
  ensureRunStoreListeners,
  getBackgroundActivePairIds,
  isQueueActive,
  isRunExecuting,
  type RunStoreState,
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

function selectStatusBarRunState(s: RunStoreState) {
  let activeRunPairId: string | null = null;
  let queuedCount = 0;
  for (const [id, run] of Object.entries(s.runsByPair)) {
    if (run.status === "running" && activeRunPairId === null) {
      activeRunPairId = id;
    } else if (run.status === "queued") {
      queuedCount += 1;
    }
  }
  const unownedBackendPairIds = getBackgroundActivePairIds(s);
  return {
    running: isRunExecuting(s),
    activeRunPairId,
    queuedCount,
    retryingPairId:
      s.activePairId && s.runsByPair[s.activePairId]?.status === "queued"
        ? s.activePairId
        : null,
    firstBgPairId: unownedBackendPairIds[0] ?? null,
    bgCount: unownedBackendPairIds.length,
    watchHealth: s.watchHealth,
  };
}

function AppStatusBar() {
  const pairs = usePairsStore(selectPairsList);
  const {
    running,
    activeRunPairId,
    queuedCount,
    retryingPairId,
    firstBgPairId,
    bgCount,
    watchHealth,
  } = useRunStore(selectStatusBarRunState);

  let activeRunPairName: string | undefined;
  let firstBgPairName: string | undefined;
  let retryingPairName: string | undefined;
  let watchingCount = 0;
  let pausedCount = 0;
  for (const pair of pairs) {
    if (pair.id === activeRunPairId) activeRunPairName = pair.name;
    if (pair.id === firstBgPairId) firstBgPairName = pair.name;
    if (pair.id === retryingPairId) retryingPairName = pair.name;
    if (pair.enabled && pair.watchEnabled) {
      if (watchHealth[pair.id]?.status === "degraded") {
        pausedCount += 1;
      } else {
        watchingCount += 1;
      }
    }
  }

  const bgSuffix =
    bgCount === 1
      ? ` · Syncing ${firstBgPairName ?? "folder pair"}`
      : bgCount > 1
        ? ` · ${bgCount} background syncs`
        : "";
  const isBusy = running || bgCount > 0;

  const statusSummary = running
    ? `Syncing ${activeRunPairName ?? "folder pair"}${queuedCount > 0 ? ` · ${queuedCount} queued` : ""}${bgSuffix}`
    : retryingPairName
      ? `Waiting to retry ${retryingPairName}${bgSuffix}`
      : bgCount === 1
        ? `Syncing ${firstBgPairName ?? "folder pair"}`
        : bgCount > 1
          ? `Syncing ${bgCount} pairs`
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
  const historyNavRef = useRef<HTMLButtonElement>(null);

  const { theme } = useSettingsStore();
  const pairsCount = usePairsStore((s) => s.pairs.length);
  const selectedPairId = usePairsStore((s) => s.selectedId);
  const queueActive = useRunStore(isQueueActive);
  const pendingConflicts = useRunStore((s) => s.pendingConflicts);

  useEffect(() => applyThemeDocument(theme), [theme]);

  useEffect(() => {
    void loadPairs();
    ensureRunStoreListeners();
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

  useEffect(
    () =>
      subscribeTauriEvent("tray://open-updates", () => {
        openView("settings");
      }),
    [openView],
  );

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

  const focusActiveNav = useCallback(() => {
    const target =
      view === "history" ? historyNavRef.current : pairsNavRef.current;
    target?.focus();
  }, [view]);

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
            ref={historyNavRef}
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

      <AppDialogHost />

      {showConflict && (
        <RunConflictDialog
          onRefreshPair={showPairForRefresh}
          onFocusFallback={focusActiveNav}
        />
      )}
    </div>
  );
}

export default App;
