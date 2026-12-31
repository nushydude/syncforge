import { listen } from "@tauri-apps/api/event";

/**
 * Subscribes to a Tauri event with unmount-safe cleanup so events arriving
 * after teardown are ignored and the listener is always released even if
 * unmount occurs before `listen()` resolves.
 */
export function subscribeTauriEvent<T>(
  event: string,
  handler: (payload: T) => void,
): () => void {
  let disposed = false;
  let unlisten: (() => void) | null = null;

  void listen<T>(event, (ev) => {
    if (!disposed) handler(ev.payload);
  })
    .then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    })
    .catch(() => {
      // Non-Tauri web preview or unit test environment.
    });

  return () => {
    disposed = true;
    unlisten?.();
  };
}
