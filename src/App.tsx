import { Suspense, lazy, useEffect, useState } from "react";
import "./App.css";
import { PairsPanel } from "./components/pairs/PairsPanel";
import { useRunStore } from "./hooks/useRunStore";
import { useSettingsStore } from "./hooks/useSettingsStore";
import { isRunExecuting } from "./store/runStore";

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

type AppView = "pairs" | "sniffer" | "duplicates" | "settings";

function NavIcon({ children }: { children: string }) {
  return (
    <span className="nav-icon" aria-hidden="true">
      {children}
    </span>
  );
}

function App() {
  const [view, setView] = useState<AppView>("pairs");
  const [mountedViews, setMountedViews] = useState<Record<AppView, boolean>>({
    pairs: true,
    sniffer: false,
    duplicates: false,
    settings: false,
  });
  const { theme } = useSettingsStore();
  // Other heavy-scan views stay locked only while a pair is actively syncing.
  const running = useRunStore(isRunExecuting);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  const openView = (next: AppView) => {
    setView(next);
    setMountedViews((prev) => (prev[next] ? prev : { ...prev, [next]: true }));
  };

  return (
    <div className="app">
      <header className="app-header">
        <div className="app-header-row">
          <div>
            <div className="app-brand-line">
              <h1>SyncForge</h1>
              {import.meta.env.DEV && (
                <span className="dev-build-badge">DEV BUILD</span>
              )}
            </div>
            <p className="tagline">Modern folder sync for your desktop</p>
          </div>
          <nav className="app-nav" aria-label="Main">
            <button
              type="button"
              className={
                view === "pairs" ? "app-nav-btn active" : "app-nav-btn"
              }
              onClick={() => openView("pairs")}
              disabled={running}
            >
              <NavIcon>⇄</NavIcon>Sync folder pairs
            </button>
            <button
              type="button"
              className={
                view === "sniffer" ? "app-nav-btn active" : "app-nav-btn"
              }
              onClick={() => openView("sniffer")}
              disabled={running}
            >
              <NavIcon>◈</NavIcon>Folder sniffer
            </button>
            <button
              type="button"
              className={
                view === "duplicates" ? "app-nav-btn active" : "app-nav-btn"
              }
              onClick={() => openView("duplicates")}
              disabled={running}
            >
              <NavIcon>⊞</NavIcon>Duplicates
            </button>
            <span className="app-nav-divider" aria-hidden="true" />
            <button
              type="button"
              className={
                view === "settings"
                  ? "app-nav-btn app-nav-settings active"
                  : "app-nav-btn app-nav-settings"
              }
              onClick={() => openView("settings")}
              disabled={running}
            >
              <NavIcon>⚙</NavIcon>Settings
            </button>
          </nav>
        </div>
      </header>
      <div className="app-view" hidden={view !== "pairs"}>
        <PairsPanel active={view === "pairs"} />
      </div>
      {mountedViews.sniffer && (
        <div className="app-view" hidden={view !== "sniffer"}>
          <Suspense fallback={null}>
            <FolderSnifferView />
          </Suspense>
        </div>
      )}
      {mountedViews.duplicates && (
        <div className="app-view" hidden={view !== "duplicates"}>
          <Suspense fallback={null}>
            <DuplicatesView />
          </Suspense>
        </div>
      )}
      {mountedViews.settings && (
        <div className="app-view" hidden={view !== "settings"}>
          <Suspense fallback={null}>
            <SettingsView />
          </Suspense>
        </div>
      )}
    </div>
  );
}

export default App;
