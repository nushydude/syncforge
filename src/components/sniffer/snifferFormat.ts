import { formatBytes } from "../../lib/formatBytes";
import type { SnifferError } from "../../types";

export { formatBytes };

export type SizeUnit = "B" | "KB" | "MB" | "GB";

const UNIT_MULTIPLIER: Record<SizeUnit, bigint> = {
  B: 1n,
  KB: 1024n,
  MB: 1024n * 1024n,
  GB: 1024n * 1024n * 1024n,
};

export function toByteString(raw: string, unit: SizeUnit): string | undefined {
  const digits = raw.replace(/\D/g, "");
  if (!digits) return undefined;
  return (BigInt(digits) * UNIT_MULTIPLIER[unit]).toString();
}

export const formatCount = (value: string | null): string =>
  BigInt(value ?? "0").toLocaleString();

export function formatPercent(value: string, total: string): string {
  const denominator = BigInt(total);
  if (denominator === 0n) return "—";
  const tenths = (BigInt(value) * 1000n) / denominator;
  return `${tenths / 10n}.${tenths % 10n}%`;
}

export function errorDetail(error: unknown): SnifferError {
  if (typeof error === "object" && error && "message" in error) {
    return error as SnifferError;
  }
  return {
    code: "failed",
    operation: "query",
    retryable: true,
    message: String(error),
  };
}

export function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 4 ? `…/${parts.slice(-4).join("/")}` : path;
}

export function localDateBoundary(
  value: string,
  nextDay = false,
): number | undefined {
  if (!value) return undefined;
  const date = new Date(`${value}T00:00:00`);
  if (nextDay) date.setDate(date.getDate() + 1);
  return date.getTime();
}
