import { invoke } from "@tauri-apps/api/core";
import { relaunch } from "@tauri-apps/plugin-process";
import { Update } from "@tauri-apps/plugin-updater";
import type { UpdateChannel } from "../types";

interface ChannelUpdateMetadata {
  rid: number;
  currentVersion: string;
  version: string;
  date?: string;
  body?: string;
  rawJson: Record<string, unknown>;
}

export function updateChannelLabel(channel: UpdateChannel): string {
  return channel === "preview" ? "Preview" : "Stable";
}

export async function syncUpdateChannel(channel: UpdateChannel): Promise<void> {
  try {
    await invoke("set_update_channel", { channel });
  } catch {
    // Ignore when running outside Tauri (e.g. web preview or unit tests).
  }
}

export async function checkUpdateChannel(
  channel: UpdateChannel,
): Promise<Update | null> {
  const metadata = await invoke<ChannelUpdateMetadata | null>(
    "check_update_channel",
    { channel },
  );
  if (!metadata || typeof metadata.version !== "string") {
    return null;
  }

  return new Update(metadata);
}

export async function downloadAndInstallChannelUpdate(
  channel: UpdateChannel,
  onProgress: (progress: number) => void,
): Promise<boolean> {
  const update = await checkUpdateChannel(channel);
  if (!update) {
    return false;
  }

  let downloaded = 0;
  let contentLength = 0;

  try {
    await update.downloadAndInstall((event) => {
      switch (event.event) {
        case "Started":
          contentLength = event.data.contentLength || 0;
          break;
        case "Progress":
          downloaded += event.data.chunkLength;
          if (contentLength > 0) {
            onProgress(Math.round((downloaded / contentLength) * 100));
          }
          break;
        case "Finished":
          onProgress(100);
          break;
      }
    });
  } finally {
    await update.close();
  }

  await relaunch();
  return true;
}
