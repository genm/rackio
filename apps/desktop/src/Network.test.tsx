import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { NetworkSettings, type NetworkApi } from "./components/NetworkSettings";
import { AdvancedSettings, diagnostics } from "./components/AdvancedSettings";
import type { NetworkSettings as Snapshot, NetworkValues, FleetSnapshot } from "./types";
import { checked, validRelay, socketKey } from "./network-model";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});
function snapshot(revision: string, saved: Partial<NetworkValues> = {}): Snapshot {
  const defaults: NetworkValues = {
    bind_port: null,
    relay_url: null,
    relay_ca_certificate: null,
    advertise_addresses: [],
  };
  const values = { ...defaults, ...saved };
  const pending = (Object.keys(defaults) as (keyof NetworkValues)[]).filter(
    (k) => JSON.stringify(values[k]) !== JSON.stringify(defaults[k]),
  );
  return {
    revision,
    restart_required: pending.length > 0,
    network: { effective: defaults, saved: values, pending_restart: pending },
  };
}
function fixture() {
  return {
    read: vi.fn<NetworkApi["read"]>().mockResolvedValue(snapshot("r1")),
    savePort: vi.fn<NetworkApi["savePort"]>(),
    setRelay: vi.fn<NetworkApi["setRelay"]>(),
    addAdvertiseAddress: vi.fn<NetworkApi["addAdvertiseAddress"]>(),
    removeAdvertiseAddress: vi.fn<NetworkApi["removeAdvertiseAddress"]>(),
  };
}
const button = (name: string) => screen.getByRole("button", { name });
const change = (field: HTMLElement, value: string) =>
  fireEvent.change(field, { target: { value } });
const url = "https://relay.example.test";
const ca = "/private/fixture.pem";
const addr = "203.0.113.7:4000";
describe("local-only policy", () => {
  it("requires explicit HTTPS and numeric sockets", () => {
    for (const invalid of [
      "http://relay.test",
      "https://foo@relay.test",
      "https://relay.test?token",
      "https://relay.test/#id",
      "https:////test",
      "https://relay.test:0",
    ])
      expect(validRelay(invalid)).toBe(false);
    for (const invalid of [
      "example.test:123",
      "203.0.113.256:80",
      "127.1:80",
      "[1:]:80",
      "[::1]:0",
      "127.0.0.1:65536",
    ])
      expect(socketKey(invalid)).toBeNull();
    expect(socketKey("[2001:db8:0::1]:443")).toBe("[2001:db8::1]:443");
    expect(socketKey(addr)).toBe(addr);
  });
  it("rejects inconsistent or incomplete readback", () => {
    const bad = snapshot("r1", { relay_url: url });
    bad.network.pending_restart = [];
    expect(() => checked(bad)).toThrow();
    expect(() => checked(snapshot("r2", { relay_ca_certificate: ca }))).toThrow();
    expect(() => checked(snapshot("r3", { advertise_addresses: [addr, addr] }))).toThrow();
  });
  it("saves relay and CA atomically, keeps running policy and clears both on direct only", async () => {
    const api = fixture();
    api.setRelay
      .mockResolvedValueOnce(snapshot("r2", { relay_url: url, relay_ca_certificate: ca }))
      .mockResolvedValueOnce(snapshot("r3"));
    const fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);
    render(<NetworkSettings api={api} />);
    const mode = await screen.findByLabelText("Connection mode");
    change(mode, "relay");
    change(screen.getByLabelText("Relay URL"), url);
    change(screen.getByLabelText(/Pinned CA/), "relative.pem");
    expect(button("Save policy")).toBeDisabled();
    change(screen.getByLabelText(/Pinned CA/), ca);
    expect(api.setRelay).not.toHaveBeenCalled();
    fireEvent.click(button("Save policy"));
    expect(await screen.findByText("Saved — agent restart required")).toBeVisible();
    expect(api.setRelay).toHaveBeenCalledWith(url, ca, "r1");
    expect(screen.getByText("Running policy").nextSibling).toHaveTextContent("Direct only");
    change(mode, "direct");
    fireEvent.click(button("Save policy"));
    await waitFor(() => expect(screen.queryByText("Saved — agent restart required")).toBeNull());
    expect(api.setRelay).toHaveBeenLastCalledWith(null, null, "r2");
    expect(fetch).not.toHaveBeenCalled();
  });
  it("keeps rejected CA editable; contradictory replies require new read", async () => {
    const api = fixture();
    api.setRelay
      .mockRejectedValueOnce({ state: "rejected", message: "Agent cannot read file" })
      .mockResolvedValueOnce(snapshot("wrong"));
    render(<NetworkSettings api={api} />);
    change(await screen.findByLabelText("Connection mode"), "relay");
    change(screen.getByLabelText("Relay URL"), url);
    change(screen.getByLabelText(/Pinned CA/), ca);
    fireEvent.click(button("Save policy"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Agent cannot read file");
    change(screen.getByLabelText(/Pinned CA/), "");
    fireEvent.click(button("Save policy"));
    await screen.findByText("Reload settings");
    expect(button("Save policy")).toBeDisabled();
    expect(screen.queryByText("Connection policy saved.")).toBeNull();
    fireEvent.click(button("Reload settings"));
    await waitFor(() => expect(button("Save policy")).toBeEnabled());
    expect(screen.getByLabelText("Relay URL")).toHaveValue(url);
  });
  it("handles canonical IPv6, duplicate refusal and remove with latest revision", async () => {
    const api = fixture();
    const canonical = "[2001:db8::1]:443";
    api.addAdvertiseAddress.mockResolvedValueOnce(
      snapshot("added", { advertise_addresses: [canonical] }),
    );
    api.removeAdvertiseAddress.mockResolvedValueOnce(snapshot("removed"));
    render(<NetworkSettings api={api} />);
    const input = await screen.findByLabelText("IP address and UDP port");
    change(input, "[2001:db8:0::1]:443");
    fireEvent.click(button("Add address"));
    await screen.findByText(/Address added/);
    expect(input).toHaveValue("");
    change(input, canonical);
    expect(button("Add address")).toBeDisabled();
    fireEvent.click(button("Remove " + canonical));
    await screen.findByText(/Address removed/);
    expect(api.removeAdvertiseAddress).toHaveBeenCalledWith(canonical, "added");
  });
  it("stops at eight addresses and marks uncertain responses as stale", async () => {
    const api = fixture();
    api.read.mockResolvedValue(
      snapshot("r8", {
        advertise_addresses: Array.from({ length: 8 }, (_, i) => "203.0.113." + i + ":4000"),
      }),
    );
    api.removeAdvertiseAddress.mockRejectedValue({ state: "uncertain", message: "Response lost" });
    render(<NetworkSettings api={api} />);
    change(await screen.findByLabelText("IP address and UDP port"), "192.0.2.100:4000");
    expect(button("Add address")).toBeDisabled();
    fireEvent.click(button("Remove " + addr));
    await screen.findByText("Reload settings");
    expect(button("Remove " + addr)).toBeDisabled();
    expect(screen.getByText(/Last read · Running addresses/)).toBeVisible();
  });
});
const fleet: FleetSnapshot = {
  daemon: "connected",
  nodes: [
    {
      id: "private-id",
      endpointId: addr,
      name: "Private name",
      trayLabel: "P",
      os: "private-os",
      state: "stale",
      path: "relayed",
      rttMs: 3456,
      detail: ca,
      trend: [],
    },
  ],
};
it("copies aggregates only on explicit action; no failed read is reported as clean", async () => {
  const api = fixture();
  api.read
    .mockRejectedValueOnce(new Error("private error"))
    .mockResolvedValueOnce(snapshot("r1", { relay_url: url }));
  const writeText = vi
    .fn()
    .mockResolvedValueOnce(undefined)
    .mockRejectedValueOnce(new Error("clipboard disabled"));
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  render(<AdvancedSettings api={api} snapshot={fleet} />);
  await waitFor(() => expect(button("Refresh diagnostics")).toBeEnabled());
  expect(screen.getByText("unknown")).toBeVisible();
  expect(screen.getByText(/Stale · Relayed · RTT unknown/)).toBeVisible();
  expect(writeText).not.toHaveBeenCalled();
  fireEvent.click(button("Refresh diagnostics"));
  await screen.findByText("required");
  fireEvent.click(button("Copy redacted diagnostics"));
  await screen.findByText("Redacted diagnostics copied.");
  const [content] = writeText.mock.calls[0];
  expect(content).toContain("relayed: 1");
  expect(content).toContain("stale: 1");
  expect(content).not.toMatch(/private|https|203\.0|3456|fixture|r1/i);
  fireEvent.click(button("Copy redacted diagnostics"));
  await screen.findByText(/Clipboard unavailable/);
  expect(diagnostics({ ...fleet, daemon: "unavailable" }, "not required")).not.toMatch(
    /stale|not required|: 0/,
  );
});
