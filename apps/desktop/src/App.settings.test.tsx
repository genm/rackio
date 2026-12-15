import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { isPermissionGranted, requestPermission } from "@tauri-apps/plugin-notification";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import App from "./App";
import {
  fetchDesktopPreferences,
  fetchFleetSnapshot,
  fetchNetworkSettings,
  saveDesktopPreferences,
  setListenPort,
} from "./desktop-client";
import type { DesktopPreferencesView, NetworkSettings } from "./types";

vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(),
  requestPermission: vi.fn(),
  sendNotification: vi.fn(),
}));

vi.mock("./desktop-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./desktop-client")>()),
  fetchDesktopPreferences: vi.fn(),
  fetchFleetSnapshot: vi.fn(),
  fetchNetworkSettings: vi.fn(),
  saveDesktopPreferences: vi.fn(),
  setListenPort: vi.fn(),
}));

function saved(overrides: Partial<DesktopPreferencesView> = {}): DesktopPreferencesView {
  return {
    version: 1,
    notificationsEnabled: false,
    notificationThreshold: "critical",
    appearance: "system",
    persisted: true,
    loadError: null,
    ...overrides,
  };
}

beforeEach(() => {
  vi.resetAllMocks();
  window.localStorage.clear();
  window.location.hash = "#/settings/general";
  vi.mocked(fetchFleetSnapshot).mockResolvedValue({ daemon: "unavailable", nodes: [] });
});

afterEach(cleanup);

describe("General notification preferences", () => {
  it("does not prompt at startup and can clear saved consent after OS permission is revoked", async () => {
    vi.mocked(fetchDesktopPreferences).mockResolvedValue(saved({ notificationsEnabled: true }));
    vi.mocked(isPermissionGranted).mockResolvedValue(false);
    vi.mocked(saveDesktopPreferences).mockResolvedValue(saved());
    render(<App />);
    expect(await screen.findByText(/Notifications are not permitted/)).toBeVisible();
    expect(requestPermission).not.toHaveBeenCalled();
    expect(saveDesktopPreferences).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Turn off saved preference" }));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Turn off saved preference" })).toBeNull();
      expect(screen.getByRole("button", { name: "Notifications off" })).toBeEnabled();
    });
    expect(saveDesktopPreferences).toHaveBeenCalledWith(
      expect.objectContaining({ notificationsEnabled: false }),
    );
    expect(requestPermission).not.toHaveBeenCalled();
  });

  it("only reports notifications on after a user opt-in and a confirmed save", async () => {
    vi.mocked(fetchDesktopPreferences).mockResolvedValue(saved());
    vi.mocked(isPermissionGranted).mockResolvedValue(false);
    vi.mocked(requestPermission).mockResolvedValue("granted");
    vi.mocked(saveDesktopPreferences)
      .mockRejectedValueOnce(new Error("read-only disk"))
      .mockResolvedValueOnce(saved({ notificationsEnabled: true }));
    render(<App />);
    const off = screen.getByRole("button", { name: "Notifications off" });
    await waitFor(() => expect(off).toBeEnabled());
    expect(requestPermission).not.toHaveBeenCalled();
    fireEvent.click(off);
    expect(await screen.findByRole("alert")).toHaveTextContent("read-only disk");
    expect(off).toHaveAttribute("aria-pressed", "false");

    fireEvent.click(off);
    expect(await screen.findByRole("button", { name: "Notifications on" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps the last persisted threshold if the native store does not confirm the change", async () => {
    vi.mocked(fetchDesktopPreferences).mockResolvedValue(saved());
    vi.mocked(saveDesktopPreferences)
      .mockResolvedValueOnce(saved({ persisted: false }))
      .mockResolvedValueOnce(saved({ notificationThreshold: "offline" }));
    render(<App />);
    const threshold = screen.getByLabelText("Notify at");
    await waitFor(() => expect(threshold).toBeEnabled());
    fireEvent.change(threshold, { target: { value: "offline" } });
    expect(await screen.findByRole("alert")).toHaveTextContent("could not be confirmed");
    expect(threshold).toHaveValue("critical");

    fireEvent.change(threshold, { target: { value: "offline" } });
    await waitFor(() => expect(threshold).toHaveValue("offline"));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(requestPermission).not.toHaveBeenCalled();
  });
});

describe("real capabilities in Settings", () => {
  it("shows offline monitored machines separately from this device and opens the real pairing dialog", async () => {
    window.location.hash = "#/settings/machines";
    vi.mocked(fetchDesktopPreferences).mockResolvedValue(saved());
    vi.mocked(fetchFleetSnapshot).mockResolvedValue({
      daemon: "connected",
      nodes: [
        {
          id: "self",
          name: "Local fixture",
          trayLabel: "L",
          os: "Linux",
          state: "healthy",
          path: "unknown",
          trend: [],
        },
        {
          id: "one",
          endpointId: "remote-one",
          name: "Remote fixture",
          trayLabel: "R",
          os: "Linux",
          state: "offline",
          path: "unknown",
          trend: [],
        },
      ],
    });
    render(<App />);
    expect(await screen.findByText("Remote fixture")).toBeVisible();
    expect(screen.getByText("Offline")).toBeVisible();
    expect(screen.queryByText("Local fixture")).toBeNull();
    expect(screen.getByText("rackio peer list")).toBeVisible();

    fireEvent.click(screen.getByRole("button", { name: "Pair machine" }));
    const dialog = await screen.findByRole("dialog", { name: "Pair a machine" });
    expect(dialog).toBeVisible();
    expect(screen.getByRole("tab", { name: "Pairing bundle" })).toBeVisible();
    expect(screen.getByRole("tab", { name: "Install over SSH" })).toBeVisible();
    expect(screen.getByRole("tab", { name: "Share this machine" })).toBeVisible();
  });

  it("does not confuse an unavailable agent with an empty monitored inventory", async () => {
    window.location.hash = "#/settings/machines";
    vi.mocked(fetchDesktopPreferences).mockResolvedValue(saved());
    render(<App />);
    expect(screen.getByText(/Cannot read monitored machines/)).toBeVisible();
    expect(screen.queryByText("No remote machines are paired.")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    expect(await screen.findByText("Unavailable", { exact: true })).toBeVisible();
    expect(screen.getByText("rackio doctor")).toBeVisible();
  });
});

function listenSettings(
  revision: string,
  stored: number | null,
  running: number | null,
): NetworkSettings {
  const policy = { relay_url: null, relay_ca_certificate: null, advertise_addresses: [] };
  return {
    revision,
    restart_required: stored !== running,
    network: {
      saved: { ...policy, bind_port: stored },
      effective: { ...policy, bind_port: running },
      pending_restart: stored === running ? [] : ["bind_port"],
    },
  };
}

describe("Network listen port", () => {
  beforeEach(() => {
    window.location.hash = "#/settings/network";
    vi.mocked(fetchDesktopPreferences).mockResolvedValue(saved());
  });

  it("requires an explicit save and reads running state after a restart", async () => {
    vi.mocked(fetchNetworkSettings)
      .mockResolvedValueOnce(listenSettings("r1", null, null))
      .mockResolvedValueOnce(listenSettings("r2", 47123, 47123));
    vi.mocked(setListenPort)
      .mockResolvedValueOnce(listenSettings("r2", 47123, null))
      .mockResolvedValueOnce(listenSettings("r3", null, 47123));
    render(<App />);
    const assignment = await screen.findByRole("combobox", { name: "Port assignment" });
    const savePort = screen.getByRole("button", { name: "Save port" });
    expect(savePort).toBeDisabled();
    expect(setListenPort).not.toHaveBeenCalled();
    fireEvent.change(assignment, { target: { value: "fixed" } });
    const field = screen.getByRole("textbox", { name: "Fixed port" });
    fireEvent.change(field, { target: { value: "65536" } });
    expect(field).toHaveAttribute("aria-invalid", "true");
    expect(savePort).toBeDisabled();
    fireEvent.change(field, { target: { value: "47123" } });
    expect(setListenPort).not.toHaveBeenCalled();
    fireEvent.click(savePort);
    expect(await screen.findByText(/Saved: agent restart required/)).toBeVisible();
    expect(screen.getByText("Automatically assigned")).toBeVisible();
    expect(setListenPort).toHaveBeenLastCalledWith(47123, "r1");

    fireEvent.click(screen.getByRole("button", { name: "Refresh from agent" }));
    await waitFor(() => expect(screen.queryByText(/Saved: agent restart required/)).toBeNull());
    expect(screen.getAllByText("47123")).toHaveLength(2);
    fireEvent.change(assignment, { target: { value: "automatic" } });
    fireEvent.click(savePort);
    expect(await screen.findByText(/Saved: agent restart required/)).toBeVisible();
    expect(setListenPort).toHaveBeenLastCalledWith(null, "r2");
  });

  it.each(["conflict", "uncertain"] as const)(
    "keeps the draft and requires readback after %s",
    async (state) => {
      vi.mocked(fetchNetworkSettings)
        .mockResolvedValueOnce(listenSettings("before", 44000, 44000))
        .mockResolvedValueOnce(listenSettings("fresh", 45000, 44000));
      vi.mocked(setListenPort)
        .mockRejectedValueOnce({ state, message: "Synthetic save could not be confirmed" })
        .mockResolvedValueOnce(listenSettings("after", 46000, 44000));
      render(<App />);
      const field = await screen.findByRole("textbox", { name: "Fixed port" });
      const savePort = screen.getByRole("button", { name: "Save port" });
      fireEvent.change(field, { target: { value: "46000" } });
      fireEvent.click(savePort);
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Synthetic save could not be confirmed",
      );
      expect(savePort).toBeDisabled();
      expect(screen.getByText("Last read running setting")).toBeVisible();
      fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
      await waitFor(() => expect(savePort).toBeEnabled());
      expect(field).toHaveValue("46000");
      expect(screen.getByText("45000")).toBeVisible();
      fireEvent.click(savePort);
      expect(await screen.findByText("46000")).toBeVisible();
      expect(setListenPort).toHaveBeenLastCalledWith(46000, "fresh");
    },
  );
});
