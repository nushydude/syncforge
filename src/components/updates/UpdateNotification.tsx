import { useEffect, useState } from "react";
import { useSettingsStore } from "../../hooks/useSettingsStore";
import {
  checkUpdateChannel,
  downloadAndInstallChannelUpdate,
  updateChannelLabel,
} from "../../services/updateService";
import type { UpdateChannel } from "../../types";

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

  useEffect(() => {
    let isCancelled = false;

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
    } catch {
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
          <span className="sf-update-title">Update failed</span>
          <div className="sf-update-actions">
            <button
              type="button"
              className="sf-btn-secondary"
              onClick={() => setStatus("idle")}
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
              className="sf-btn-primary"
              onClick={() => void handleUpdate()}
            >
              Update &amp; Relaunch
            </button>
            <button
              type="button"
              className="sf-btn-secondary"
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
