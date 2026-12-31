import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { useSettingsStore } from "../../hooks/useSettingsStore";
import {
  checkUpdateChannel,
  downloadAndInstallChannelUpdate,
  syncUpdateChannel,
  updateChannelLabel,
} from "../../services/updateService";
import type { UpdateChannel } from "../../types";

interface TrayUpdateEvent {
  status: "available" | "upToDate" | "error";
  channel: UpdateChannel;
  version?: string;
  body?: string;
  error?: string;
}

interface AvailableUpdate {
  version: string;
  body?: string;
  channel: UpdateChannel;
}

type InstallStatus = "idle" | "downloading" | "installError";

const INITIAL_UPDATE_CHECK_DELAY_MS = 8000;
const PERIODIC_UPDATE_CHECK_MS = 1000 * 60 * 60 * 4;

export function UpdateNotification({
  initialCheckDelayMs = INITIAL_UPDATE_CHECK_DELAY_MS,
}: {
  initialCheckDelayMs?: number;
} = {}) {
  const { updateChannel } = useSettingsStore();
  const [updateInfo, setUpdateInfo] = useState<AvailableUpdate | null>(null);
  const [status, setStatus] = useState<InstallStatus>("idle");
  const [progress, setProgress] = useState(0);
  const [installError, setInstallError] = useState<string | null>(null);

  useEffect(() => {
    let isCancelled = false;

    void syncUpdateChannel(updateChannel);

    async function refreshAvailableUpdate() {
      try {
        const update = await checkUpdateChannel(updateChannel);
        try {
          if (isCancelled) return;
          setUpdateInfo(
            update
              ? {
                  version: update.version,
                  body: update.body,
                  channel: updateChannel,
                }
              : null,
          );
        } finally {
          await update?.close();
        }
      } catch {
        // Silent background check failure (e.g. offline or non-Tauri web preview).
      }
    }

    const initialCheckTimer = setTimeout(() => {
      void refreshAvailableUpdate();
    }, initialCheckDelayMs);

    const interval = setInterval(() => {
      void refreshAvailableUpdate();
    }, PERIODIC_UPDATE_CHECK_MS);

    return () => {
      isCancelled = true;
      clearTimeout(initialCheckTimer);
      clearInterval(interval);
    };
  }, [initialCheckDelayMs, updateChannel]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;

    void invoke<TrayUpdateEvent | null>("get_tray_update_status")
      .then((payload) => {
        if (
          disposed ||
          !payload ||
          typeof payload !== "object" ||
          !("status" in payload)
        ) {
          return;
        }
        if (
          payload.status === "available" &&
          typeof payload.version === "string"
        ) {
          setUpdateInfo({
            version: payload.version,
            body: payload.body,
            channel: payload.channel,
          });
        }
      })
      .catch(() => {
        // Non-Tauri web preview or unit test environment.
      });

    void listen<TrayUpdateEvent>("tray://update-status", ({ payload }) => {
      if (disposed) return;
      if (payload.status === "available" && payload.version) {
        setUpdateInfo({
          version: payload.version,
          body: payload.body,
          channel: payload.channel,
        });
      } else if (payload.status === "upToDate") {
        setUpdateInfo(null);
      }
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
  }, []);

  const handleUpdate = async () => {
    const channel = updateInfo?.channel ?? updateChannel;
    try {
      setStatus("downloading");
      setProgress(0);
      const didInstall = await downloadAndInstallChannelUpdate(
        channel,
        setProgress,
      );
      if (!didInstall) {
        setStatus("idle");
        setUpdateInfo(null);
      }
    } catch (error) {
      setInstallError(error instanceof Error ? error.message : String(error));
      setStatus("installError");
    }
  };

  if (
    updateInfo === null &&
    status !== "downloading" &&
    status !== "installError"
  ) {
    return null;
  }

  return (
    <aside
      className={`sf-update-banner${status === "downloading" ? " busy" : ""}`}
      role="status"
      aria-live="polite"
    >
      {status === "downloading" && (
        <div className="sf-update-content">
          <span className="sf-update-title">
            Downloading update… {progress}%
          </span>
          <div className="sf-update-progress" aria-hidden="true">
            <div
              className="sf-update-progress-fill"
              style={{ width: `${progress}%` }}
            />
          </div>
        </div>
      )}

      {status === "installError" && (
        <div className="sf-update-content">
          <span className="sf-update-title">
            {installError ? `Update failed: ${installError}` : "Update failed"}
          </span>
          <div className="sf-update-actions">
            <button
              type="button"
              className="btn-secondary"
              onClick={() => {
                setInstallError(null);
                setUpdateInfo(null);
                setStatus("idle");
              }}
            >
              Dismiss
            </button>
          </div>
        </div>
      )}

      {status === "idle" && updateInfo && (
        <div className="sf-update-content">
          <span className="sf-update-title">
            {updateChannelLabel(updateInfo.channel)} update available: v
            {updateInfo.version}
          </span>
          <div className="sf-update-actions">
            <button
              type="button"
              className="btn-primary"
              onClick={() => void handleUpdate()}
            >
              Update &amp; Relaunch
            </button>
            <button
              type="button"
              className="btn-secondary"
              onClick={() => setUpdateInfo(null)}
            >
              Later
            </button>
          </div>
        </div>
      )}
    </aside>
  );
}
