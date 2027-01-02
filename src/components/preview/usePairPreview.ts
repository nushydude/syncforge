import { useCallback, useEffect, useRef, useState } from "react";
import { usePairsStore } from "../../hooks/usePairsStore";
import type { PairsStoreState } from "../../store/pairsStore";
import {
  emptyPairPreview,
  isPreviewRefreshRequired,
} from "../../store/pairsStore";

/**
 * Subscribes to a pair's preview state and manages preview-results view toggle + focus.
 */
export function usePairPreview(pairId: string) {
  const preview = usePairsStore(
    useCallback(
      (s: PairsStoreState) => s.previews[pairId] ?? emptyPairPreview,
      [pairId],
    ),
  );
  const [showResults, setShowResults] = useState(false);
  const resultsTitleRef = useRef<HTMLHeadingElement>(null);
  const resultsTriggerRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    setShowResults(false);
  }, [pairId, preview.plan]);

  useEffect(() => {
    if (showResults) {
      window.requestAnimationFrame(() => resultsTitleRef.current?.focus());
    }
  }, [showResults]);

  const previewNeedsRefresh = isPreviewRefreshRequired(preview.error);
  // Warnings still deserve a look, so only a warning-free empty plan is "clean".
  const previewIsClean =
    preview.plan !== null &&
    (preview.plan.actionCount ?? preview.plan.actions.length) === 0 &&
    (preview.plan.scanWarnings?.length ?? 0) === 0;

  return {
    preview,
    showResults,
    setShowResults,
    resultsTitleRef,
    resultsTriggerRef,
    previewNeedsRefresh,
    previewIsClean,
  };
}
