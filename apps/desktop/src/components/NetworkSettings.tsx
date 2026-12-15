import { useCallback, useEffect, useRef, useState } from "react";

import { describeSettingsFailure, type SettingsFailureView } from "../settings-failure";
import type { NetworkSettings as NetworkSnapshot } from "../types";

export interface NetworkApi {
  read(): Promise<NetworkSnapshot>;
  savePort(port: number | null, expectedRevision: string): Promise<NetworkSnapshot>;
}

const recoveryText: Record<SettingsFailureView["recovery"], string> = {
  fix_input: "Correct the value and try again.",
  reload_and_reapply: "Settings changed elsewhere. Reload before applying your edit.",
  restart_daemon: "The daemon reported a saved change. Reload to see its current status.",
  read_back: "The outcome is unknown. Reload settings before saving again.",
  retry_later: "The local agent is unavailable. Check that it is running, then retry.",
  check_access: "Check that this account has access to the local agent and reload.",
};

function validPort(port: unknown): port is number | null {
  return (
    port === null ||
    (typeof port === "number" && Number.isInteger(port) && port > 0 && port <= 65535)
  );
}

function checked(snapshot: NetworkSnapshot): NetworkSnapshot {
  if (
    !snapshot.revision ||
    !Array.isArray(snapshot.network?.pending_restart) ||
    !validPort(snapshot.network.saved?.bind_port) ||
    !validPort(snapshot.network.effective?.bind_port) ||
    typeof snapshot.restart_required !== "boolean" ||
    snapshot.network.pending_restart.includes("bind_port") !==
      (snapshot.network.saved.bind_port !== snapshot.network.effective.bind_port) ||
    snapshot.restart_required !== snapshot.network.pending_restart.length > 0
  ) {
    throw new Error("The agent returned incomplete or inconsistent network settings.");
  }
  return snapshot;
}

function portLabel(port: number | null): string {
  return port === null ? "Automatically assigned" : String(port);
}

export function NetworkSettings({ api }: { api: NetworkApi }) {
  const [settings, setSettings] = useState<NetworkSnapshot | null>(null);
  const [mode, setMode] = useState<"automatic" | "fixed">("automatic");
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(true);
  const [confirmed, setConfirmed] = useState(false);
  const [mustReload, setMustReload] = useState(false);
  const [error, setError] = useState<SettingsFailureView | null>(null);
  // Ignore results from a view that was closed or a previous read. In-flight
  // mutations still finish in the daemon and a fresh page always reads back.
  const generation = useRef(0);
  const dirty = useRef(false);
  const pendingPort = settings?.network.pending_restart.includes("bind_port") ?? false;

  const read = useCallback(async () => {
    const request = ++generation.current;
    setBusy(true);
    setError(null);
    setConfirmed(false);
    try {
      const current = checked(await api.read());
      if (generation.current !== request) return;
      setSettings(current);
      setMustReload(false);
      // Refresh must not overwrite the port text someone has been trying to
      // save across a conflict or uncertain response. A clean draft follows
      // the daemon rather than offering to overwrite freshly read settings.
      if (!dirty.current) {
        const port = current.network.saved.bind_port;
        setMode(port === null ? "automatic" : "fixed");
        setInput(port === null ? "" : String(port));
      }
    } catch (failure: unknown) {
      if (generation.current !== request) return;
      setError(describeSettingsFailure(failure));
      setMustReload(true);
    } finally {
      if (generation.current === request) setBusy(false);
    }
  }, [api]);

  useEffect(() => {
    void read();
    return () => {
      generation.current++;
    };
  }, [read]);

  const port = mode === "automatic" ? null : Number(input);
  const valid = (mode === "automatic" || /^\d{1,5}$/.test(input)) && validPort(port);
  const changed = settings !== null && port !== settings.network.saved.bind_port;

  async function save(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!settings || busy || mustReload || !changed || !valid) return;
    const request = ++generation.current;
    setBusy(true);
    setConfirmed(false);
    setError(null);
    try {
      const current = checked(await api.savePort(port, settings.revision));
      if (current.network.saved.bind_port !== port) {
        throw new Error("The returned settings did not confirm the requested port.");
      }
      if (generation.current !== request) return;
      setSettings(current);
      dirty.current = false;
      setConfirmed(true);
    } catch (failure: unknown) {
      if (generation.current !== request) return;
      const described = describeSettingsFailure(failure);
      setError(described);
      setMustReload(described.recovery !== "fix_input");
    } finally {
      if (generation.current === request) setBusy(false);
    }
  }

  return (
    <div className="settings-content">
      <section className="settings-content" aria-labelledby="listen-port-title" aria-busy={busy}>
        <h3 id="listen-port-title">UDP listen port</h3>
        <p>
          A fixed port keeps the same port after a restart. Changing it can leave already-paired
          viewers with an old address. Rackio does not test reachability or restart the agent here.
        </p>
        {settings === null && busy ? <p role="status">Reading network settings…</p> : null}
        {settings === null ? null : (
          <>
            <dl className="settings-diagnostics">
              <div>
                <dt>{mustReload ? "Last read saved setting" : "Saved setting"}</dt>
                <dd>{portLabel(settings.network.saved.bind_port)}</dd>
              </div>
              <div>
                <dt>{mustReload ? "Last read running setting" : "Running endpoint setting"}</dt>
                <dd>{portLabel(settings.network.effective.bind_port)}</dd>
              </div>
            </dl>
            {pendingPort && !mustReload ? (
              <p className="settings-unavailable" role="status">
                Saved: agent restart required to use the saved listen port. Refresh after
                restarting.
              </p>
            ) : confirmed && !mustReload ? (
              <p role="status">Saved. The running endpoint already uses this setting.</p>
            ) : null}
            <form onSubmit={(event) => void save(event)} className="settings-content">
              <fieldset className="network-port-fields" disabled={busy || mustReload}>
                <legend>Change saved listen port</legend>
                <label>
                  Port assignment
                  <select
                    value={mode}
                    onChange={(event) => {
                      setConfirmed(false);
                      dirty.current = true;
                      setMode(event.target.value === "fixed" ? "fixed" : "automatic");
                    }}
                  >
                    <option value="automatic">Automatic</option>
                    <option value="fixed">Fixed</option>
                  </select>
                </label>
                {mode === "fixed" ? (
                  <>
                    <label>
                      Fixed port
                      <input
                        value={input}
                        inputMode="numeric"
                        aria-invalid={input.length > 0 && !valid}
                        aria-describedby="fixed-port-help"
                        onChange={(event) => {
                          setConfirmed(false);
                          dirty.current = true;
                          setInput(event.target.value);
                        }}
                      />
                    </label>
                    <p id="fixed-port-help">Enter a whole number from 1 to 65535.</p>
                  </>
                ) : null}
                <button className="secondary-button" type="submit" disabled={!valid || !changed}>
                  {busy ? "Waiting for agent…" : "Save port"}
                </button>
              </fieldset>
            </form>
          </>
        )}
        {error === null ? null : (
          <div className="settings-unavailable" role="alert">
            <strong>{recoveryText[error.recovery]}</strong>
            <p>{error.message}</p>
          </div>
        )}
        <div>
          <button
            className="secondary-button"
            type="button"
            onClick={() => void read()}
            disabled={busy}
          >
            {mustReload ? "Reload settings" : "Refresh from agent"}
          </button>
        </div>
      </section>
      <div className="settings-unavailable" role="note">
        <p>Relay and advertised-address changes are still CLI-only.</p>
        <code>rackio relay --help</code>
        <code>rackio advertise-address --help</code>
      </div>
    </div>
  );
}
