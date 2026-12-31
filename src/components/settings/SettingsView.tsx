import { useRef, useState } from "react";
import { useSettingsStore } from "../../hooks/useSettingsStore";
import {
  checkUpdateChannel,
  downloadAndInstallChannelUpdate,
  updateChannelLabel,
} from "../../services/updateService";
import { updateAppSettings } from "../../store/settingsStore";
import type { ConflictPolicy, UpdateChannel } from "../../types";

const conflictPolicies: Array<{ value: ConflictPolicy; label: string }> = [
  { value: "newerWins", label: "Newer file wins" },
  { value: "left", label: "Always use left" },
  { value: "right", label: "Always use right" },
  { value: "keepBoth", label: "Keep both files" },
  { value: "ask", label: "Ask before resolving" },
];

function formatUpdateError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "Unknown error";
}

export function SettingsView() {
  const settings = useSettingsStore();
  const [updateCheckState, setUpdateCheckState] = useState<
    | { kind: "idle" }
    | { kind: "checking" }
    | { kind: "upToDate" }
    | { kind: "available"; version: string; channel: UpdateChannel }
    | { kind: "downloading"; progress: number }
    | { kind: "error"; source: "check" | "install"; message: string }
  >({ kind: "idle" });
  const checkRequestIdRef = useRef(0);

  const handleCheckForUpdates = async () => {
    const requestId = ++checkRequestIdRef.current;
    const channel = settings.updateChannel;
    setUpdateCheckState({ kind: "checking" });
    try {
      const update = await checkUpdateChannel(channel);
      try {
        if (requestId !== checkRequestIdRef.current) {
          return;
        }
        if (!update) {
          setUpdateCheckState({ kind: "upToDate" });
        } else {
          setUpdateCheckState({
            kind: "available",
            version: update.version,
            channel,
          });
        }
      } finally {
        await update?.close();
      }
    } catch (error) {
      if (requestId !== checkRequestIdRef.current) {
        return;
      }
      setUpdateCheckState({
        kind: "error",
        source: "check",
        message: formatUpdateError(error),
      });
    }
  };

  const handleInstallUpdate = async (channel: UpdateChannel) => {
    setUpdateCheckState({ kind: "downloading", progress: 0 });
    try {
      const installed = await downloadAndInstallChannelUpdate(
        channel,
        (progress) => setUpdateCheckState({ kind: "downloading", progress }),
      );
      if (!installed) {
        setUpdateCheckState({ kind: "upToDate" });
      }
    } catch (error) {
      setUpdateCheckState({
        kind: "error",
        source: "install",
        message: formatUpdateError(error),
      });
    }
  };

  return (
    <section className="settings-view" aria-labelledby="settings-title">
      <header className="workspace-header">
        <div>
          <h2 id="settings-title">Settings</h2>
          <p>
            Choose the defaults SyncForge uses for new pairs and manual sync
            runs.
          </p>
        </div>
      </header>

      <div className="settings-card">
        <h3>Sync defaults</h3>
        <label className="field">
          Default conflict policy for new pairs
          <select
            value={settings.defaultConflictPolicy}
            onChange={(event) =>
              updateAppSettings({
                defaultConflictPolicy: event.target.value as ConflictPolicy,
              })
            }
          >
            {conflictPolicies.map((policy) => (
              <option key={policy.value} value={policy.value}>
                {policy.label}
              </option>
            ))}
          </select>
        </label>
        <label className="field checkbox-field">
          <input
            type="checkbox"
            checked={settings.confirmBeforeRun}
            onChange={(event) =>
              updateAppSettings({ confirmBeforeRun: event.target.checked })
            }
          />
          Confirm before starting a manual sync
        </label>
        <label className="field checkbox-field">
          <input
            type="checkbox"
            checked={settings.moveDeletesToRecycleBin}
            onChange={(event) =>
              updateAppSettings({
                moveDeletesToRecycleBin: event.target.checked,
              })
            }
          />
          Move deleted files to the Recycle Bin
        </label>
        <label className="field checkbox-field">
          <input
            type="checkbox"
            checked={settings.verifyHashesAfterCopy}
            onChange={(event) =>
              updateAppSettings({ verifyHashesAfterCopy: event.target.checked })
            }
          />
          Verify file hashes after copying
        </label>
      </div>

      <div className="settings-card">
        <h3>Appearance</h3>
        <label className="field">
          Theme
          <select
            value={settings.theme}
            onChange={(event) =>
              updateAppSettings({
                theme: event.target.value as typeof settings.theme,
              })
            }
          >
            <option value="system">System default</option>
            <option value="light">Light</option>
            <option value="dark">Dark</option>
          </select>
        </label>
      </div>

      <div className="settings-card">
        <h3>Updates</h3>
        <label className="field">
          Update channel
          <select
            value={settings.updateChannel}
            disabled={
              updateCheckState.kind === "checking" ||
              updateCheckState.kind === "downloading"
            }
            onChange={(event) => {
              checkRequestIdRef.current++;
              updateAppSettings({
                updateChannel: event.target.value as UpdateChannel,
              });
              setUpdateCheckState({ kind: "idle" });
            }}
          >
            <option value="stable">Stable (recommended)</option>
            <option value="preview">Preview (early beta builds)</option>
          </select>
        </label>
        <div className="settings-update-row">
          <button
            type="button"
            onClick={() => void handleCheckForUpdates()}
            disabled={
              updateCheckState.kind === "checking" ||
              updateCheckState.kind === "downloading"
            }
          >
            {updateCheckState.kind === "checking"
              ? "Checking…"
              : "Check for updates"}
          </button>
          {updateCheckState.kind === "available" && (
            <button
              type="button"
              className="btn-primary"
              onClick={() => void handleInstallUpdate(updateCheckState.channel)}
            >
              Update to v{updateCheckState.version} &amp; Relaunch
            </button>
          )}
          <span className="settings-update-status" role="status">
            {updateCheckState.kind === "upToDate" &&
              `You're up to date (${updateChannelLabel(settings.updateChannel)}).`}
            {updateCheckState.kind === "available" &&
              `${updateChannelLabel(updateCheckState.channel)} v${updateCheckState.version} is available.`}
            {updateCheckState.kind === "downloading" &&
              `Downloading update… ${updateCheckState.progress}%`}
            {updateCheckState.kind === "error" &&
              `${updateCheckState.source === "install" ? "Update failed" : "Update check failed"}: ${updateCheckState.message}`}
          </span>
        </div>
      </div>

      <p className="settings-saved" role="status">
        Settings are saved automatically on this computer when local storage is
        available.
      </p>
    </section>
  );
}
