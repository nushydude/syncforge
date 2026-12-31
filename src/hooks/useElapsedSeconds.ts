import { useEffect, useState } from "react";

function elapsedFrom(startedAt: number | null | undefined): number {
  if (!startedAt) return 0;
  return Math.max(0, Math.floor((Date.now() - startedAt) / 1000));
}

export function useElapsedSeconds(
  active: boolean,
  startedAt: number | null | undefined,
): number {
  const [elapsedSeconds, setElapsedSeconds] = useState(() =>
    active ? elapsedFrom(startedAt) : 0,
  );

  useEffect(() => {
    if (!active || !startedAt) {
      setElapsedSeconds(0);
      return;
    }
    setElapsedSeconds(elapsedFrom(startedAt));
    const timer = window.setInterval(() => {
      setElapsedSeconds(elapsedFrom(startedAt));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [active, startedAt]);

  return elapsedSeconds;
}
