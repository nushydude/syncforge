const JEDEC_UNITS = ["KB", "MB", "GB", "TB", "PB", "EB"] as const;
const IEC_UNITS = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] as const;

export type ByteUnitStyle = "jedec" | "iec";

/**
 * Formats byte counts from numbers, bigints, or decimal integer strings.
 * - `"jedec"` (default): `B`, `KB`, `MB`, `GB`, `TB`, `PB`, `EB` (1 decimal < 10, whole >= 10)
 * - `"iec"`: `B`, `KiB`, `MiB`, `GiB`, ... (1 decimal for KiB/MiB, 2 decimals for GiB+)
 */
export function formatBytes(
  value: number | bigint | string,
  style: ByteUnitStyle = "jedec",
): string {
  if (typeof value === "string" || typeof value === "bigint") {
    const bytes = typeof value === "bigint" ? value : BigInt(value);
    if (bytes < 1024n) return `${bytes.toLocaleString()} B`;
    const units = style === "iec" ? IEC_UNITS : JEDEC_UNITS;
    let divisor = 1024n;
    let unit = 0;
    while (bytes >= divisor * 1024n && unit < units.length - 1) {
      divisor *= 1024n;
      unit += 1;
    }
    const tenths = (bytes * 10n) / divisor;
    return tenths >= 100n
      ? `${(tenths / 10n).toLocaleString()} ${units[unit]}`
      : `${tenths / 10n}.${tenths % 10n} ${units[unit]}`;
  }

  if (value < 1024) return `${value} B`;
  const units = style === "iec" ? IEC_UNITS : JEDEC_UNITS;
  let scaled = value;
  let unit = -1;
  while (scaled >= 1024 && unit < units.length - 1) {
    scaled /= 1024;
    unit += 1;
  }
  if (style === "iec") {
    const decimals = unit >= 2 ? 2 : 1;
    return `${scaled.toFixed(decimals)} ${units[unit]}`;
  }
  return `${scaled.toFixed(scaled >= 10 ? 0 : 1)} ${units[unit]}`;
}
