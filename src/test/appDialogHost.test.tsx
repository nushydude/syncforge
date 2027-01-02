import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { AppDialogHost } from "../components/common/AppDialogHost";
import {
  requestConfirm,
  requestPrompt,
  resetDialogStoreForTests,
} from "../store/dialogStore";

describe("AppDialogHost", () => {
  afterEach(() => {
    resetDialogStoreForTests();
  });

  it("renders a styled confirm modal and resolves true or false on user action", async () => {
    render(<AppDialogHost />);

    let confirmed: boolean | undefined;
    act(() => {
      void requestConfirm({
        title: "Delete folder pair?",
        message: 'Delete pair "Docs"?',
        confirmLabel: "Delete pair",
        tone: "danger",
      }).then((value) => {
        confirmed = value;
      });
    });

    expect(
      screen.getByRole("dialog", { name: "Delete folder pair?" }),
    ).toBeInTheDocument();
    expect(screen.getByText('Delete pair "Docs"?')).toBeInTheDocument();

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Delete pair" }));
    });
    await Promise.resolve();

    expect(confirmed).toBe(true);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    let cancelled: boolean | undefined;
    act(() => {
      void requestConfirm({
        title: "Start sync?",
        message: 'Start sync for "Docs"?',
      }).then((value) => {
        cancelled = value;
      });
    });

    act(() => {
      fireEvent.keyDown(document, { key: "Escape" });
    });
    await Promise.resolve();

    expect(cancelled).toBe(false);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("renders a styled prompt modal and returns the entered value or null on cancel", async () => {
    render(<AppDialogHost />);

    let entered: string | null | undefined;
    act(() => {
      void requestPrompt({
        title: "Rename item",
        label: "New name",
        defaultValue: "old.txt",
        confirmLabel: "Continue",
      }).then((value) => {
        entered = value;
      });
    });

    const input = screen.getByLabelText("New name");
    expect(input).toHaveValue("old.txt");

    fireEvent.change(input, { target: { value: "renamed.txt" } });
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    });
    await Promise.resolve();

    expect(entered).toBe("renamed.txt");

    let dismissed: string | null | undefined;
    act(() => {
      void requestPrompt({
        title: "Rename item",
        label: "New name",
        defaultValue: "old.txt",
      }).then((value) => {
        dismissed = value;
      });
    });

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    });
    await Promise.resolve();

    expect(dismissed).toBeNull();
  });
});
