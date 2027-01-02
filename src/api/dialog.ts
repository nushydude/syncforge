import { invoke } from "@tauri-apps/api/core";

export function pickFolder(): Promise<string | null> {
  return invoke<string | null>("pick_folder");
}

export function pathExists(path: string): Promise<boolean> {
  return invoke<boolean>("path_exists", { path });
}

export function pathsEqual(a: string, b: string): Promise<boolean> {
  return invoke<boolean>("paths_equal", { a, b });
}
