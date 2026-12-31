import type { RefObject } from "react";
import { markPreviewReviewed } from "../../store/pairsStore";
import type { FolderPair, PreviewSummary } from "../../types";
import { PreviewResults } from "./PreviewResults";

interface PairPreviewCardProps {
  pairId: string;
  plan: PreviewSummary;
  isClean: boolean;
  reviewRequired: boolean;
  disabled?: boolean;
  triggerRef: RefObject<HTMLButtonElement | null>;
  onOpenResults: () => void;
}

export function PairPreviewReadyCard({
  pairId,
  plan,
  isClean,
  reviewRequired,
  disabled,
  triggerRef,
  onOpenResults,
}: PairPreviewCardProps) {
  return (
    <section
      className={
        isClean
          ? "preview-ready-card preview-ready-clean"
          : "preview-ready-card"
      }
      aria-live="polite"
    >
      <div>
        <strong>{isClean ? "Nothing to sync" : "Preview ready"}</strong>
        <p>
          {isClean
            ? "Both folders are already identical."
            : "Review the planned changes before syncing."}
        </p>
      </div>
      {/* Nothing to page through when the plan is empty. */}
      {!isClean && (
        <button
          ref={triggerRef}
          type="button"
          onClick={() => {
            if (plan.planId) markPreviewReviewed(pairId, plan.planId);
            onOpenResults();
          }}
          disabled={disabled}
        >
          {reviewRequired ? "Review refreshed preview" : "View results"}
        </button>
      )}
    </section>
  );
}

interface PairPreviewResultsViewProps {
  pair: FolderPair;
  plan: PreviewSummary;
  backLabel: string;
  disabled?: boolean;
  resultsTitleRef: RefObject<HTMLHeadingElement | null>;
  triggerRef: RefObject<HTMLButtonElement | null>;
  onClose: () => void;
}

export function PairPreviewResultsView({
  pair,
  plan,
  backLabel,
  disabled,
  resultsTitleRef,
  triggerRef,
  onClose,
}: PairPreviewResultsViewProps) {
  return (
    <>
      <button
        type="button"
        className="preview-back-button"
        onClick={() => {
          onClose();
          window.requestAnimationFrame(() => triggerRef.current?.focus());
        }}
        disabled={disabled}
      >
        {backLabel}
      </button>
      <PreviewResults
        plan={plan}
        pair={pair}
        resultsTitleRef={resultsTitleRef}
      />
    </>
  );
}
