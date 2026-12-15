import { useMemo, useState } from "react";

import type { NetworkSettings, NetworkValues } from "../types";
import type { NetworkApi } from "./NetworkSettings";
import type { SettingsSection } from "../settings-route";
import { initialDesktopState } from "../state-model";
import { fakeApi } from "./AlertsSettings.fixture";
import { SettingsShell } from "./SettingsShell";

/** Holds the section and close state the app would, around a fake daemon. */
export function SettingsShellFixture({
  start = "general",
  online = false,
}: {
  start?: SettingsSection;
  online?: boolean;
}) {
  const [section, setSection] = useState<SettingsSection>(start);
  const [closed, setClosed] = useState(false);
  const api = useMemo(() => fakeApi("ok"), []);
  const network = useMemo(
    () =>
      online
        ? onlineApi()
        : {
            read: async () => {
              throw { state: "unavailable", message: "Fixture agent is stopped" };
            },
            setRelay: unavailable,
            addAdvertiseAddress: unavailable,
            removeAdvertiseAddress: unavailable,
            savePort: async () => {
              throw new Error("The unavailable fixture must not save");
            },
          },
    [online],
  );
  if (closed) return <p>dashboard</p>;
  return (
    <SettingsShell
      section={section}
      onNavigate={setSection}
      onClose={() => setClosed(true)}
      alertsApi={api}
      networkApi={network}
      snapshot={online ? { daemon: "connected", nodes: [] } : initialDesktopState.snapshot}
      pairingControls={{
        pairing: initialDesktopState.pairing,
        pairingShare: initialDesktopState.pairingShare,
        sshBootstrap: initialDesktopState.sshBootstrap,
        onPair: async () => undefined,
        onCreatePairingShare: async () => undefined,
        onInspectSshHost: async () => undefined,
        onInstallViaSsh: async () => undefined,
      }}
      notifications={{
        status: { state: "disabled", threshold: "critical" },
        onEnable: async () => undefined,
        onDisable: () => undefined,
        onThresholdChange: () => undefined,
      }}
    />
  );
}

async function unavailable(): Promise<never> {
  throw new Error("No network in fixture");
}

function onlineApi(): NetworkApi {
  const effective: NetworkValues = {
    bind_port: null,
    advertise_addresses: [],
    relay_url: null,
    relay_ca_certificate: null,
  };
  let saved = { ...effective };
  let revision = 0;
  async function update(expected: string, patch: Partial<NetworkValues>): Promise<NetworkSettings> {
    if (expected !== String(revision)) throw { state: "conflict", message: "Unexpected revision" };
    saved = { ...saved, ...patch };
    revision++;
    return read();
  }
  async function read(): Promise<NetworkSettings> {
    const pending = (Object.keys(saved) as (keyof NetworkValues)[]).filter(
      (key) => JSON.stringify(saved[key]) !== JSON.stringify(effective[key]),
    );
    return {
      revision: String(revision),
      network: { saved, effective, pending_restart: pending },
      restart_required: pending.length > 0,
    };
  }
  return {
    read,
    savePort: (port, rev) => update(rev, { bind_port: port }),
    setRelay: (url, ca, rev) => update(rev, { relay_url: url, relay_ca_certificate: ca }),
    addAdvertiseAddress: (entry, rev) =>
      update(rev, { advertise_addresses: [...saved.advertise_addresses, entry] }),
    removeAdvertiseAddress: (entry, rev) =>
      update(rev, {
        advertise_addresses: saved.advertise_addresses.filter((address) => address !== entry),
      }),
  };
}
