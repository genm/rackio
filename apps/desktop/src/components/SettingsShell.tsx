import { useEffect, useRef } from "react";

import type { AlertsApi } from "../alerts-api";
import { SETTINGS_SECTIONS, type SettingsSection } from "../settings-route";
import { AlertsSettings } from "./AlertsSettings";

const TITLES: Record<SettingsSection, string> = {
  general: "General",
  machines: "Machines",
  alerts: "Alerts",
  network: "Network",
  advanced: "Advanced",
};

/**
 * What to use until a section has its own page. A section is never rendered
 * with controls that do nothing: it says plainly that it is not built yet and
 * names the way to do the same thing today.
 */
const UNAVAILABLE: Record<
  Exclude<SettingsSection, "alerts">,
  { body: string; command?: string }
> = {
  general: {
    body: "Launch at login and appearance cannot be changed here yet. Desktop notification choices are in the dashboard header.",
  },
  machines: {
    body: "Pairing and monitoring are managed from Pair machine on the dashboard. Trust management for machines that monitor this one is not available in the desktop yet.",
  },
  network: {
    body: "Relay, listen port and advertised addresses cannot be changed here yet. Use the rackio command on this machine, for example:",
    command: "rackio listen-port set 47123",
  },
  advanced: {
    body: "Diagnostics are not shown here yet. Run this on the machine to check its configuration:",
    command: "rackio doctor",
  },
};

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
}: {
  section: SettingsSection;
  onNavigate: (section: SettingsSection) => void;
  onClose: () => void;
  alertsApi: AlertsApi;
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
          {section === "alerts" ? (
            <AlertsSettings api={alertsApi} />
          ) : (
            <div className="settings-unavailable" role="note">
              <p>{UNAVAILABLE[section].body}</p>
              {UNAVAILABLE[section].command === undefined ? null : (
                <code>{UNAVAILABLE[section].command}</code>
              )}
            </div>
          )}
        </section>
      </div>
    </main>
  );
}
