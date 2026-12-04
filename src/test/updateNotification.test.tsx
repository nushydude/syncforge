import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { UpdateNotification } from "../components/updates/UpdateNotification";
import * as updateService from "../services/updateService";
import {
  resetSettingsForTests,
  updateAppSettings,
} from "../store/settingsStore";

vi.mock("../services/updateService", async () => {
  const actual = await vi.importActual<
    typeof import("../services/updateService")
  >("../services/updateService");
  return {
    ...actual,
    checkUpdateChannel: vi.fn(),
    downloadAndInstallChannelUpdate: vi.fn(),
  };
});

describe("UpdateNotification", () => {
  beforeEach(() => {
    resetSettingsForTests();
    vi.mocked(updateService.checkUpdateChannel).mockReset();
    vi.mocked(updateService.downloadAndInstallChannelUpdate).mockReset();
  });

  it("shows available update banner and allows dismissing with Later", async () => {
    const close = vi.fn().mockResolvedValue(undefined);
    vi.mocked(updateService.checkUpdateChannel).mockResolvedValueOnce({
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
    vi.mocked(updateService.checkUpdateChannel).mockResolvedValueOnce({
      version: "0.15.0-beta.1",
      close: vi.fn().mockResolvedValue(undefined),
    } as never);
    vi.mocked(updateService.downloadAndInstallChannelUpdate).mockImplementation(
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
      expect(
        updateService.downloadAndInstallChannelUpdate,
      ).toHaveBeenCalledWith("preview", expect.any(Function));
    });
  });
});
