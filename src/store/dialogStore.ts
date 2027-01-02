import { createStore } from "../lib/createStore";

export interface ConfirmDialogOptions {
  title: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
  tone?: "primary" | "danger";
}

export interface PromptDialogOptions {
  title: string;
  message?: string;
  label?: string;
  defaultValue?: string;
  placeholder?: string;
  confirmLabel?: string;
  cancelLabel?: string;
}

export type ActiveDialog =
  | ({ kind: "confirm"; id: number } & ConfirmDialogOptions)
  | ({ kind: "prompt"; id: number } & PromptDialogOptions);

interface DialogQueueItem {
  dialog: ActiveDialog;
  resolve: (value: boolean | string | null) => void;
}

interface DialogStoreState {
  active: ActiveDialog | null;
}

const dialogStore = createStore<DialogStoreState>({ active: null });

let hostMountCount = 0;
let nextDialogId = 1;
let currentItem: DialogQueueItem | null = null;
const pendingQueue: DialogQueueItem[] = [];

export const getDialogState = dialogStore.getState;
export const subscribeDialog = dialogStore.subscribe;

export function registerDialogHost(): () => void {
  hostMountCount += 1;
  return () => {
    hostMountCount = Math.max(0, hostMountCount - 1);
  };
}

function pumpDialogs(): void {
  if (currentItem || pendingQueue.length === 0) return;
  currentItem = pendingQueue.shift() ?? null;
  dialogStore.setState({ active: currentItem?.dialog ?? null });
  dialogStore.emit();
}

export function requestConfirm(
  options: ConfirmDialogOptions,
): Promise<boolean> {
  if (hostMountCount === 0) {
    if (typeof window === "undefined") return Promise.resolve(true);
    return Promise.resolve(window.confirm(options.message));
  }
  return new Promise<boolean>((resolve) => {
    pendingQueue.push({
      dialog: { kind: "confirm", id: nextDialogId++, ...options },
      resolve: (value) => resolve(Boolean(value)),
    });
    pumpDialogs();
  });
}

export function requestPrompt(
  options: PromptDialogOptions,
): Promise<string | null> {
  if (hostMountCount === 0) {
    if (typeof window === "undefined") return Promise.resolve(null);
    return Promise.resolve(
      window.prompt(options.label ?? options.title, options.defaultValue ?? ""),
    );
  }
  return new Promise<string | null>((resolve) => {
    pendingQueue.push({
      dialog: { kind: "prompt", id: nextDialogId++, ...options },
      resolve: (value) => resolve(typeof value === "string" ? value : null),
    });
    pumpDialogs();
  });
}

export function resolveActiveDialog(value: boolean | string | null): void {
  const item = currentItem;
  currentItem = null;
  dialogStore.setState({ active: null });
  dialogStore.emit();
  item?.resolve(value);
  pumpDialogs();
}

export function resetDialogStoreForTests(): void {
  currentItem = null;
  pendingQueue.length = 0;
  hostMountCount = 0;
  dialogStore.setState({ active: null });
  dialogStore.emit();
}
