import { useEffect, useId, useRef, useState } from "react";
import { createStoreHook } from "../../hooks/createStoreHook";
import {
  getDialogState,
  registerDialogHost,
  resolveActiveDialog,
  subscribeDialog,
} from "../../store/dialogStore";

const useDialogStore = createStoreHook(subscribeDialog, getDialogState);

export function AppDialogHost() {
  const active = useDialogStore((s) => s.active);
  const [promptValue, setPromptValue] = useState("");
  const modalRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const titleId = useId();
  const descId = useId();

  useEffect(() => registerDialogHost(), []);

  useEffect(() => {
    if (!active) return;
    if (active.kind === "prompt") {
      setPromptValue(active.defaultValue ?? "");
    }
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    window.requestAnimationFrame(() => {
      if (active.kind === "prompt") {
        inputRef.current?.focus();
        inputRef.current?.select();
      } else {
        cancelRef.current?.focus();
      }
    });

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        resolveActiveDialog(active.kind === "prompt" ? null : false);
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
  }, [active]);

  if (!active) return null;

  if (active.kind === "prompt") {
    return (
      <div
        className="sf-modal-backdrop"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={active.message ? descId : undefined}
      >
        <form
          className="sf-modal"
          onSubmit={(event) => {
            event.preventDefault();
            resolveActiveDialog(promptValue);
          }}
        >
          <div ref={modalRef}>
            <h3 id={titleId}>{active.title}</h3>
            {active.message && (
              <p id={descId} className="sf-modal-desc">
                {active.message}
              </p>
            )}
            <label className="sf-modal-label">
              {active.label ?? "Value"}
              <input
                ref={inputRef}
                type="text"
                className="sf-modal-input"
                value={promptValue}
                placeholder={active.placeholder}
                onChange={(event) => setPromptValue(event.target.value)}
              />
            </label>
            <div className="sf-modal-footer">
              <button
                ref={cancelRef}
                type="button"
                className="btn-secondary"
                onClick={() => resolveActiveDialog(null)}
              >
                {active.cancelLabel ?? "Cancel"}
              </button>
              <button
                type="submit"
                className="btn-primary"
                disabled={!promptValue.trim()}
              >
                {active.confirmLabel ?? "Continue"}
              </button>
            </div>
          </div>
        </form>
      </div>
    );
  }

  return (
    <div
      className="sf-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      aria-describedby={descId}
    >
      <div className="sf-modal" ref={modalRef}>
        <h3 id={titleId}>{active.title}</h3>
        <p id={descId} className="sf-modal-desc sf-modal-message">
          {active.message}
        </p>
        <div className="sf-modal-footer">
          <button
            ref={cancelRef}
            type="button"
            className="btn-secondary"
            onClick={() => resolveActiveDialog(false)}
          >
            {active.cancelLabel ?? "Cancel"}
          </button>
          <button
            type="button"
            className={
              active.tone === "danger" ? "btn-danger-solid" : "btn-primary"
            }
            onClick={() => resolveActiveDialog(true)}
          >
            {active.confirmLabel ?? "Confirm"}
          </button>
        </div>
      </div>
    </div>
  );
}
