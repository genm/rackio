import { useCallback, useEffect, useRef, useState } from "react";

import { checked, validPort, maxAddresses, socketKey, validRelay } from "../network-model";
import { describeSettingsFailure, type SettingsFailureView } from "../settings-failure";
import type { NetworkSettings as NetworkSnapshot } from "../types";

export interface NetworkApi {
  setRelay(url: string | null, ca: string | null, revision: string): Promise<NetworkSnapshot>;
  addAdvertiseAddress(address: string, revision: string): Promise<NetworkSnapshot>;
  removeAdvertiseAddress(address: string, revision: string): Promise<NetworkSnapshot>;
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

function portLabel(port: number | null): string {
  return port === null ? "Automatically assigned" : String(port);
}

export function NetworkSettings({ api }: { api: NetworkApi }) {
  const [settings, setSettings] = useState<NetworkSnapshot | null>(null);
  const [relayDraft, setRelayDraft] = useState<{ url: string | null; ca: string } | null>(null);
  const [address, setAddress] = useState("");
  const [notice, setNotice] = useState("");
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
    setNotice("");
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
    await mutate(
      () => api.savePort(port, settings.revision),
      (saved) => saved.bind_port === port,
      () => {
        dirty.current = false;
        setConfirmed(true);
      },
    );
  }

  async function mutate(
    write: () => Promise<NetworkSnapshot>,
    matches: (saved: NetworkSnapshot["network"]["saved"]) => boolean,
    success: () => void,
  ) {
    if (!settings || busy || mustReload) return;
    const request = ++generation.current;
    setBusy(true);
    setConfirmed(false);
    setNotice("");
    setError(null);
    try {
      const current = checked(await write());
      if (!matches(current.network.saved))
        throw new Error("The agent did not confirm the requested change. Reload settings.");
      if (generation.current !== request) return;
      setSettings(current);
      success();
    } catch (failure: unknown) {
      if (generation.current !== request) return;
      const described = describeSettingsFailure(failure);
      setError(described);
      setMustReload(described.recovery !== "fix_input");
    } finally {
      if (generation.current === request) setBusy(false);
    }
  }

  const saved = settings?.network.saved;
  const draft = relayDraft ?? {
    url: saved?.relay_url ?? null,
    ca: saved?.relay_ca_certificate ?? "",
  };
  const url = draft.url?.trim() ?? null;
  const ca = url === null ? null : draft.ca.trim() || null;
  const validUrl = url === null || validRelay(url);
  const validCa = ca === null || /^(?:\/|[A-Za-z]:[\\/])/.test(ca);
  const relayChanged = url !== saved?.relay_url || ca !== saved?.relay_ca_certificate;
  const candidate = address.trim();
  const key = socketKey(candidate);
  const addresses = saved?.advertise_addresses ?? [];
  const duplicate = addresses.some((entry) => socketKey(entry) === key);
  const canAdd = key !== null && !duplicate && addresses.length < maxAddresses;

  function changeAddress(value: string, add: boolean) {
    if (!settings || (add && !canAdd)) return;
    const expected = add ? [...addresses, value] : addresses.filter((item) => item !== value);
    void mutate(
      () =>
        add
          ? api.addAdvertiseAddress(value, settings.revision)
          : api.removeAdvertiseAddress(value, settings.revision),
      (next) =>
        next.advertise_addresses.length === expected.length &&
        expected.every((entry) =>
          next.advertise_addresses.some(
            (actual) =>
              entry === actual ||
              (socketKey(entry) !== null && socketKey(entry) === socketKey(actual)),
          ),
        ),
      () => {
        if (add) setAddress("");
        setNotice(add ? "Address added." : "Address removed.");
      },
    );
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
      </section>
      {!settings ? (
        <div className="settings-unavailable" role="note">
          <p>Network settings require a working local agent. For command-line help:</p>
          <code>rackio relay --help</code>
          <code>rackio advertise-address --help</code>
        </div>
      ) : (
        <>
          <section aria-labelledby="relay-title" className="settings-content">
            <h3 id="relay-title">Connection policy</h3>
            <p>
              Direct paths are preferred. A relay is used only when explicitly configured. Saving
              does not test connectivity.
            </p>
            <dl className="settings-diagnostics">
              {(["saved", "effective"] as const).map((side) => {
                const v = settings.network[side];
                return (
                  <div key={side}>
                    <dt>
                      {mustReload ? "Last read · " : ""}
                      {side === "saved" ? "Saved policy" : "Running policy"}
                    </dt>
                    <dd>
                      {v.relay_url ?? "Direct only"}
                      {v.relay_url ? (
                        <small> · {v.relay_ca_certificate ?? "Public roots"}</small>
                      ) : null}
                    </dd>
                  </div>
                );
              })}
            </dl>
            <form
              onSubmit={(event) => {
                event.preventDefault();
                if (validUrl && validCa && relayChanged)
                  void mutate(
                    () => api.setRelay(url, ca, settings.revision),
                    (next) => next.relay_url === url && next.relay_ca_certificate === ca,
                    () => {
                      setRelayDraft(null);
                      setNotice("Connection policy saved.");
                    },
                  );
              }}
            >
              <fieldset className="network-port-fields" disabled={busy || mustReload}>
                <legend>Change saved policy</legend>
                <label>
                  Connection mode
                  <select
                    value={draft.url === null ? "direct" : "relay"}
                    onChange={(e) => {
                      setNotice("");
                      setRelayDraft(
                        e.target.value === "direct"
                          ? { url: null, ca: "" }
                          : { url: saved?.relay_url ?? "", ca: saved?.relay_ca_certificate ?? "" },
                      );
                    }}
                  >
                    <option value="direct">Direct only</option>
                    <option value="relay">Explicit self-hosted relay</option>
                  </select>
                </label>
                {draft.url === null ? (
                  saved?.relay_url ? (
                    <p>Saving direct only clears the relay and pinned CA together.</p>
                  ) : null
                ) : (
                  <>
                    <label>
                      Relay URL
                      <input
                        autoComplete="off"
                        spellCheck={false}
                        value={draft.url}
                        placeholder="https://relay.example.test"
                        aria-invalid={!!draft.url && !validUrl}
                        onChange={(e) => {
                          setNotice("");
                          setRelayDraft({ ...draft, url: e.target.value });
                        }}
                      />
                    </label>
                    {!validUrl ? (
                      <p>Enter an HTTPS URL without credentials, query or fragment.</p>
                    ) : null}
                    <label>
                      Pinned CA file (optional)
                      <input
                        autoComplete="off"
                        spellCheck={false}
                        value={draft.ca}
                        aria-invalid={!validCa}
                        onChange={(e) => {
                          setNotice("");
                          setRelayDraft({ ...draft, ca: e.target.value });
                        }}
                      />
                    </label>
                    <p>
                      An absolute file path must be readable by the agent. A pinned CA replaces the
                      public roots for relay connections.
                    </p>
                  </>
                )}
                <button
                  type="submit"
                  className="secondary-button"
                  disabled={!relayChanged || !validUrl || !validCa}
                >
                  Save policy
                </button>
              </fieldset>
            </form>
          </section>
          <section aria-labelledby="addresses-title" className="settings-content">
            <h3 id="addresses-title">Advertised addresses</h3>
            <p>
              Enter addresses manually. New pairing bundles use saved addresses immediately. The
              endpoint changes on restart. Already paired viewers may keep old addresses.
            </p>
            <dl className="settings-diagnostics">
              <div>
                <dt>{mustReload ? "Last read · " : ""}Running addresses</dt>
                <dd>{settings.network.effective.advertise_addresses.join(", ") || "None"}</dd>
              </div>
            </dl>
            <form
              onSubmit={(event) => {
                event.preventDefault();
                changeAddress(candidate, true);
              }}
            >
              <fieldset className="network-port-fields" disabled={busy || mustReload}>
                <legend>
                  {mustReload ? "Last read · " : ""}Saved addresses ({addresses.length}/
                  {maxAddresses})
                </legend>
                {addresses.map((entry) => (
                  <div key={entry} className="saved-address">
                    <code>{entry}</code>
                    <button
                      type="button"
                      className="secondary-button"
                      aria-label={"Remove " + entry}
                      onClick={() => changeAddress(entry, false)}
                    >
                      Remove
                    </button>
                  </div>
                ))}
                <label>
                  IP address and UDP port
                  <input
                    value={address}
                    spellCheck={false}
                    autoComplete="off"
                    placeholder="203.0.113.7:4000"
                    aria-invalid={!!candidate && !canAdd}
                    onChange={(e) => {
                      setNotice("");
                      setAddress(e.target.value);
                    }}
                  />
                </label>
                <p>
                  {addresses.length >= maxAddresses
                    ? "Remove an address before adding another."
                    : duplicate && key
                      ? "Already saved."
                      : "Use IPv4:port or [IPv6]:port with a port from 1 to 65535."}
                </p>
                <button type="submit" className="secondary-button" disabled={!canAdd}>
                  Add address
                </button>
              </fieldset>
            </form>
          </section>

          {settings.restart_required && !mustReload ? (
            <div role="note" className="settings-unavailable">
              <strong>Saved — agent restart required</strong>
              <p>
                Restart the agent outside Rackio using systemd on Linux, launchd on macOS or
                Services on Windows. For a foreground daemon, stop and start it manually. Refresh
                from agent to verify.
              </p>
            </div>
          ) : null}
        </>
      )}
      <div className="network-actions">
        {notice ? (
          <p role="status">
            {notice}
            {settings?.restart_required ? " Restart required." : ""}
          </p>
        ) : null}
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
      </div>
    </div>
  );
}
