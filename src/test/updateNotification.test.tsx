import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { UpdateNotification } from "../components/updates/UpdateNotification";
import * as updatesApi from "../api/updates";
import {
  resetSettingsForTests,
  updateAppSettings,
} from "../store/settingsStore";

vi.mock("../api/updates", async () => {
  const actual =
    await vi.importActual<typeof import("../api/updates")>("../api/updates");
  return {
    ...actual,
    checkUpdateChannel: vi.fn(),
    downloadAndInstallChannelUpdate: vi.fn(),
  };
});

describe("UpdateNotification", () => {
  beforeEach(() => {
    resetSettingsForTests();
    vi.mocked(updatesApi.checkUpdateChannel).mockReset();
    vi.mocked(updatesApi.downloadAndInstallChannelUpdate).mockReset();
  });

  it("shows available update banner and allows dismissing with Later", async () => {
    const close = vi.fn().mockResolvedValue(undefined);
    vi.mocked(updatesApi.checkUpdateChannel).mockResolvedValueOnce({
      version: "0.15.0",
      body: "New release",
      close,
    } as never);

    render(<UpdateNotification initialCheckDelayMs={0} />);

    await waitFor(() => {
      expect(
        screen.getByText(/Stable update available: v0\.15\.0/i),
      ).toBeInTheDocument();
    });
    expect(close).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Later" }));
    expect(
      screen.queryByText(/Stable update available: v0\.15\.0/i),
    ).not.toBeInTheDocument();
  });

  it("downloads and installs when Update & Relaunch is clicked", async () => {
    updateAppSettings({ updateChannel: "preview" });
    vi.mocked(updatesApi.checkUpdateChannel).mockResolvedValueOnce({
      version: "0.15.0-beta.1",
      close: vi.fn().mockResolvedValue(undefined),
    } as never);
    vi.mocked(updatesApi.downloadAndInstallChannelUpdate).mockImplementation(
      (_channel, onProgress) => {
        onProgress(50);
        return Promise.resolve(true);
      },
    );

    render(<UpdateNotification initialCheckDelayMs={0} />);

    await waitFor(() => {
      expect(
        screen.getByText(/Preview update available: v0\.15\.0-beta\.1/i),
      ).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: /Update & Relaunch/i }));

    await waitFor(() => {
      expect(updatesApi.downloadAndInstallChannelUpdate).toHaveBeenCalledWith(
        "preview",
        expect.any(Function),
      );
    });
  });
});
