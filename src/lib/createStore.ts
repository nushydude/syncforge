export type StoreListener = () => void;

export interface Store<TState> {
  getState: () => TState;
  setState: (next: TState) => void;
  patchState: (patch: Partial<TState>) => void;
  subscribe: (listener: StoreListener) => () => void;
  emit: () => void;
}

export function createStore<TState>(initial: TState): Store<TState> {
  let state = initial;
  const listeners = new Set<StoreListener>();

  const emit = () => {
    listeners.forEach((listener) => listener());
  };

  return {
    getState: () => state,
    setState: (next) => {
      state = next;
    },
    patchState: (patch) => {
      state = { ...state, ...patch };
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    emit,
  };
}
