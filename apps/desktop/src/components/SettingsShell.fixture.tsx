import { useMemo, useState } from "react";

import type { SettingsSection } from "../settings-route";
import { fakeApi } from "./AlertsSettings.fixture";
import { SettingsShell } from "./SettingsShell";

/** Holds the section and close state the app would, around a fake daemon. */
export function SettingsShellFixture({ start = "general" }: { start?: SettingsSection }) {
  const [section, setSection] = useState<SettingsSection>(start);
  const [closed, setClosed] = useState(false);
  const api = useMemo(() => fakeApi("ok"), []);
  if (closed) return <p>dashboard</p>;
  return (
    <SettingsShell
      section={section}
      onNavigate={setSection}
      onClose={() => setClosed(true)}
      alertsApi={api}
    />
  );
}
