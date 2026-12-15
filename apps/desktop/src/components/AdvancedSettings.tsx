import { getVersion } from "@tauri-apps/api/app";
import { useEffect, useState } from "react";
import { nodeStateRegistry, connectionPathRegistry, isLiveNodeState } from "../state-model";
import { checked } from "../network-model";
import type { FleetSnapshot } from "../types";
import type { NetworkApi } from "./NetworkSettings";

type Restart = "required" | "not required" | "unknown";
const paths = Object.keys(connectionPathRegistry);
const states = Object.keys(nodeStateRegistry);

// Emit only constants and counts. Never stringify the daemon response or use
// daemon strings as keys: it can contain names, paths, credentials or metrics.
export function diagnostics(snapshot: FleetSnapshot, restart: Restart) {
  if (snapshot.daemon !== "connected")
    return "Rackio · local agent unavailable\nRestart: unknown\nRemote inventory unavailable";
  const peers = snapshot.nodes.filter((node) => typeof node.endpointId === "string");
  return [
    "Rackio · local agent connected",
    "Restart: " + restart,
    "Monitored machines: " + peers.length,
    ...states.map((state) => state + ": " + peers.filter((peer) => peer.state === state).length),
    ...paths.map((path) => path + ": " + peers.filter((peer) => peer.path === path).length),
  ].join("\n");
}

export function AdvancedSettings({ snapshot, api }: { snapshot: FleetSnapshot; api: NetworkApi }) {
  const [version, setVersion] = useState("Unknown");
  const [refresh, setRefresh] = useState(0);
  const [busy, setBusy] = useState(false);
  const [restart, setRestart] = useState<Restart>("unknown");
  const [copy, setCopy] = useState("");
  const connected = snapshot.daemon === "connected";
  const remotes = snapshot.nodes.filter((node) => typeof node.endpointId === "string");
  useEffect(() => {
    let active = true;
    setRestart("unknown");
    setCopy("");
    setBusy(connected);
    void getVersion().then(
      (v) => {
        if (active) setVersion(v);
      },
      () => {
        if (active) setVersion("Unknown");
      },
    );
    if (connected)
      void api
        .read()
        .then(checked)
        .then((settings) => {
          if (active) setRestart(settings.restart_required ? "required" : "not required");
        })
        .catch(() => {
          if (active) setRestart("unknown");
        })
        .finally(() => {
          if (active) setBusy(false);
        });
    return () => {
      active = false;
    };
  }, [api, connected, refresh]);
  async function copySummary() {
    try {
      await navigator.clipboard.writeText(diagnostics(snapshot, restart));
      setCopy("Redacted diagnostics copied.");
    } catch {
      setCopy("Clipboard unavailable. Nothing was copied.");
    }
  }
  return (
    <div className="settings-content">
      <dl className="settings-diagnostics">
        <div>
          <dt>Local agent</dt>
          <dd>{connected ? "Connected" : "Unavailable"}</dd>
        </div>
        <div>
          <dt>Desktop version</dt>
          <dd>{version}</dd>
        </div>
        <div>
          <dt>Agent version</dt>
          <dd>Unknown</dd>
        </div>
        <div>
          <dt>Network restart</dt>
          <dd>{busy ? "Checking…" : connected ? restart : "unknown"}</dd>
        </div>
      </dl>
      <h3>Monitored machines</h3>
      <p>
        Latest reports, not a connection test. Paths and latency may be stale when a machine stops
        responding.
      </p>
      {connected && remotes.length === 0 ? (
        <p>No remote machines are paired.</p>
      ) : connected ? (
        <dl className="settings-diagnostics">
          {remotes.map((node) => (
            <div key={node.id}>
              <dt>{node.name}</dt>
              <dd>
                {nodeStateRegistry[node.state]?.label ?? "Unknown state"} ·{" "}
                {connectionPathRegistry[node.path]?.label ?? "Unknown path"} ·{" "}
                {!isLiveNodeState(node.state) || node.rttMs == null
                  ? "RTT unknown"
                  : node.rttMs + " ms"}
              </dd>
            </div>
          ))}
        </dl>
      ) : (
        <p>Remote inventory unavailable.</p>
      )}
      <p>
        Only agent connection status, restart status and aggregate counts are copied. No addresses,
        names, logs, IDs or readings.
      </p>
      <div>
        <button
          type="button"
          className="secondary-button"
          disabled={busy}
          onClick={() => setRefresh((n) => n + 1)}
        >
          Refresh diagnostics
        </button>
        <button
          type="button"
          className="secondary-button"
          disabled={busy}
          onClick={() => void copySummary()}
        >
          Copy redacted diagnostics
        </button>
      </div>
      {copy ? <p role="status">{copy}</p> : null}
      <div className="settings-unavailable" role="note">
        <p>For more diagnostics, run this on the machine:</p>
        <code>rackio doctor</code>
      </div>
    </div>
  );
}
