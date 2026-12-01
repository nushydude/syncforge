/**
 * Strips Windows verbatim path prefixes (`\\?\` and `\\?\UNC\`) for UI display
 * while preserving the raw path for filesystem / IPC commands.
 */
export function formatDisplayPath(path: string): string {
  if (!path) return path;
  if (path.startsWith("\\\\?\\UNC\\")) {
    return `\\\\${path.slice(8)}`;
  }
  if (path.startsWith("\\\\?\\")) {
    return path.slice(4);
  }
  return path;
}
