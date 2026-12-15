import { type ComponentProps, useEffect, useRef } from "react";

import type { AlertsApi } from "../alerts-api";
import { SETTINGS_SECTIONS, type SettingsSection } from "../settings-route";
import { nodeStateRegistry } from "../state-model";
import type { FleetSnapshot } from "../types";
import { AlertsSettings } from "./AlertsSettings";
import { NotificationControls, type NotificationControlsProps } from "./NotificationControls";
import { PairMachineControl } from "./PairMachineControl";

const TITLES: Record<SettingsSection, string> = {
  general: "General",
  machines: "Machines",
  alerts: "Alerts",
  network: "Network",
  advanced: "Advanced",
};

function MachinesSettings({
  snapshot,
  pairing,
}: {
  snapshot: FleetSnapshot;
  pairing: ComponentProps<typeof PairMachineControl>;
}) {
  const remotes = snapshot.nodes.filter((node) => typeof node.endpointId === "string");
  return (
    <div className="settings-content">
      <section aria-labelledby="monitored-machines-title" className="settings-content">
        <h3 id="monitored-machines-title">Machines this device monitors</h3>
        {snapshot.daemon !== "connected" ? (
          <p>Cannot read monitored machines while the local agent is unavailable.</p>
        ) : remotes.length === 0 ? (
          <p>No remote machines are paired.</p>
        ) : (
          <ul className="settings-machines-list">
            {remotes.map((node) => (
              <li key={node.id}>
                <span>{node.name}</span>
                <span>{nodeStateRegistry[node.state].label}</span>
              </li>
            ))}
          </ul>
        )}
      </section>
      <div>
        <PairMachineControl {...pairing} />
      </div>
      <section className="settings-unavailable" aria-labelledby="inbound-viewers-title">
        <h3 id="inbound-viewers-title">Viewers allowed to monitor this device</h3>
        <p>
          This is a separate relationship. The desktop cannot list or revoke these viewers yet. On
          this device, run:
        </p>
        <code>rackio peer list</code>
      </section>
    </div>
  );
}

/**
 * The Settings destination: section navigation plus the section's page.
 *
 * It renders without asking the daemon anything, so Settings opens even when
 * the daemon is down; a section that needs the daemon reports that itself.
 */
export function SettingsShell({
  section,
  onNavigate,
  onClose,
  alertsApi,
  notifications,
  snapshot,
  pairingControls,
}: {
  section: SettingsSection;
  onNavigate: (section: SettingsSection) => void;
  onClose: () => void;
  alertsApi: AlertsApi;
  notifications: NotificationControlsProps;
  snapshot: FleetSnapshot;
  pairingControls: ComponentProps<typeof PairMachineControl>;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  const first = useRef(true);
  useEffect(() => {
    // Move focus to the new page's heading when the section changes, so a
    // keyboard or screen-reader user lands on the content they chose. Not on
    // first render: opening Settings should not steal focus from the opener's
    // own handling.
    if (first.current) {
      first.current = false;
      return;
    }
    heading.current?.focus();
  }, [section]);

  return (
    <main className="settings-shell">
      <header className="settings-topbar">
        <button type="button" className="secondary-button" onClick={onClose}>
          ← Dashboard
        </button>
        <h1>Settings</h1>
      </header>
      <div className="settings-layout">
        <nav aria-label="Settings sections">
          <ul>
            {SETTINGS_SECTIONS.map((entry) => (
              <li key={entry}>
                <button
                  type="button"
                  aria-current={entry === section ? "page" : undefined}
                  onClick={() => onNavigate(entry)}
                >
                  {TITLES[entry]}
                </button>
              </li>
            ))}
          </ul>
        </nav>
        <section className="settings-page" aria-labelledby="settings-page-title">
          <h2 id="settings-page-title" ref={heading} tabIndex={-1}>
            {TITLES[section]}
          </h2>
          {section === "general" ? (
            <div className="general-settings">
              <p>
                Desktop notifications appear on this computer when a machine needs attention. They
                do not change the monitored machine’s alert rules.
              </p>
              <NotificationControls {...notifications} />
              <p className="settings-unavailable" role="note">
                Launch at login and appearance are not configurable here yet.
              </p>
            </div>
          ) : section === "alerts" ? (
            <AlertsSettings api={alertsApi} />
          ) : section === "machines" ? (
            <MachinesSettings snapshot={snapshot} pairing={pairingControls} />
          ) : section === "advanced" ? (
            <div className="settings-content">
              <dl className="settings-diagnostics">
                <div>
                  <dt>Local agent</dt>
                  <dd>{snapshot.daemon === "connected" ? "Connected" : "Unavailable"}</dd>
                </div>
              </dl>
              <div className="settings-unavailable" role="note">
                <p>For more diagnostics, run this on the machine:</p>
                <code>rackio doctor</code>
              </div>
            </div>
          ) : (
            <div className="settings-unavailable" role="note">
              <p>
                Relay, listen port and advertised addresses cannot be changed here yet. Use the
                rackio command on this machine, for example:
              </p>
              <code>rackio listen-port set 47123</code>
              <p>Network changes may require a daemon restart before taking effect.</p>
            </div>
          )}
        </section>
      </div>
    </main>
  );
}
