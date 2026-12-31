import { useEffect, useRef } from "react";
import { formatDisplayPath } from "../../lib/formatPath";

export interface RecycleConfirmModalProps {
  open: boolean;
  title: string;
  description: string;
  metaBadges: string[];
  paths: string[];
  busy?: boolean;
  error?: string | null;
  onCancel: () => void;
  onConfirm: () => void;
}

export function RecycleConfirmModal({
  open,
  title,
  description,
  metaBadges,
  paths,
  busy = false,
  error = null,
  onCancel,
  onConfirm,
}: RecycleConfirmModalProps) {
  const modalRef = useRef<HTMLDivElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const busyRef = useRef(busy);
  busyRef.current = busy;
  const onCancelRef = useRef(onCancel);
  onCancelRef.current = onCancel;

  useEffect(() => {
    if (!open) return;
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    cancelRef.current?.focus();

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busyRef.current) {
        event.preventDefault();
        onCancelRef.current();
        return;
      }
      if (event.key === "Tab" && modalRef.current) {
        const focusable = modalRef.current.querySelectorAll<HTMLElement>(
          'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])',
        );
        if (focusable.length === 0) return;
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        if (event.shiftKey && document.activeElement === first) {
          event.preventDefault();
          last.focus();
        } else if (!event.shiftKey && document.activeElement === last) {
          event.preventDefault();
          first.focus();
        }
      }
    };

    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
      previousFocusRef.current?.focus?.();
    };
  }, [open]);

  if (!open) return null;

  return (
    <div
      className="sf-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="recycle-modal-title"
      aria-describedby="recycle-modal-desc"
    >
      <div className="sf-modal" ref={modalRef}>
        <h3 id="recycle-modal-title">{title}</h3>
        <p id="recycle-modal-desc" className="sf-modal-desc">
          {description}
        </p>
        {metaBadges.length > 0 && (
          <div className="sf-modal-meta">
            {metaBadges.map((badge) => (
              <span key={badge} className="sf-pill sf-pill-warn">
                {badge}
              </span>
            ))}
          </div>
        )}
        <div className="sf-modal-paths">
          {paths.map((itemPath) => (
            <div key={itemPath} title={formatDisplayPath(itemPath)}>
              {formatDisplayPath(itemPath)}
            </div>
          ))}
        </div>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        <div className="sf-modal-footer">
          <button
            ref={cancelRef}
            type="button"
            className="btn-secondary"
            disabled={busy}
            onClick={onCancel}
          >
            Cancel
          </button>
          <button
            type="button"
            className="btn-danger-solid"
            disabled={busy}
            onClick={onConfirm}
          >
            {busy ? "Verifying and recycling…" : "Move to Recycle Bin"}
          </button>
        </div>
      </div>
    </div>
  );
}
