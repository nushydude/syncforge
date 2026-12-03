import type { ConflictPolicy } from "./pair";

export type UpdateChannel = "stable" | "preview";

export interface AppSettings {
  defaultConflictPolicy: ConflictPolicy;
  confirmBeforeRun: boolean;
  moveDeletesToRecycleBin: boolean;
  verifyHashesAfterCopy: boolean;
  theme: "system" | "light" | "dark";
  updateChannel: UpdateChannel;
}

export const defaultAppSettings = (): AppSettings => ({
  defaultConflictPolicy: "newerWins",
  confirmBeforeRun: true,
  moveDeletesToRecycleBin: true,
  verifyHashesAfterCopy: false,
  theme: "system",
  updateChannel: "stable",
});

export const APP_SETTINGS_STORAGE_KEY = "syncforge.appSettings";
