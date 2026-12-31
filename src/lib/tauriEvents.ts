import { listen } from "@tauri-apps/api/event";

/**
 * Subscribes to a Tauri event with unmount-safe cleanup so events arriving
 * after teardown are ignored and the listener is always released even if
 * unmount occurs before `listen()` resolves.
 */
export function subscribeTauriEvent<T>(
  event: string,
  handler: (payload: T) => void,
  onError?: (error: unknown) => void,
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
    .catch((error) => {
      if (!disposed) {
        onError?.(error);
      }
    });

  return () => {
    disposed = true;
    unlisten?.();
  };
}

export interface EventSubscription {
  ensure: () => Promise<void>;
  reset: () => void;
}

/**
 * Lazy, idempotent store-level Tauri event subscription with optional initial
 * hydration that yields if a live event arrives first.
 */
export function createEventSubscription<T>({
  event,
  onEvent,
  loadInitial,
  rethrow = false,
}: {
  event: string;
  onEvent: (payload: T) => void;
  loadInitial?: () => Promise<T | undefined>;
  rethrow?: boolean;
}): EventSubscription {
  let promise: Promise<void> | null = null;
  let unlisten: (() => void) | null = null;

  return {
    ensure() {
      if (promise) return promise;
      promise = (async () => {
        try {
          let receivedChange = false;
          unlisten = await listen<T>(event, (ev) => {
            receivedChange = true;
            onEvent(ev.payload);
          });
          if (loadInitial) {
            const initial = await loadInitial().catch(() => undefined);
            if (initial !== undefined && !receivedChange) {
              onEvent(initial);
            }
          }
        } catch (error) {
          unlisten?.();
          unlisten = null;
          promise = null;
          if (rethrow) throw error;
        }
      })();
      return promise;
    },
    reset() {
      unlisten?.();
      unlisten = null;
      promise = null;
    },
  };
}
