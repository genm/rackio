import type { NotificationState, NotificationThreshold } from "../types";

export interface NotificationControlsProps {
  status: NotificationState;
  onEnable: () => Promise<void>;
  onDisable: () => void;
  onThresholdChange: (threshold: NotificationThreshold) => void;
  savedEnabled?: boolean;
  busy?: boolean;
  editable?: boolean;
  saveError?: string | null;
}

export function NotificationControls({
  status,
  onEnable,
  onDisable,
  onThresholdChange,
  savedEnabled = false,
  busy = false,
  editable = true,
  saveError,
}: NotificationControlsProps) {
  const active = status.state === "enabled";
  return (
    <section className="notification-settings" aria-label="Alert notifications" aria-busy={busy}>
      <div className="notification-controls">
        <label>
          Notify at
          <select
            value={status.threshold}
            disabled={!editable || busy || status.state === "requesting"}
            onChange={(event) => onThresholdChange(event.target.value as NotificationThreshold)}
          >
            <option value="warning">Warning</option>
            <option value="degraded">Degraded</option>
            <option value="critical">Critical</option>
            <option value="offline">Offline</option>
          </select>
        </label>
        <button
          type="button"
          className="secondary-button notification-toggle"
          onClick={() => (active ? onDisable() : void onEnable())}
          disabled={!editable || busy || status.state === "requesting"}
          aria-pressed={active}
        >
          {status.state === "requesting"
            ? "Checking permission…"
            : active
              ? "Notifications on"
              : "Notifications off"}
        </button>
        {savedEnabled && !active && status.state !== "requesting" ? (
          <button
            type="button"
            className="secondary-button"
            disabled={!editable || busy}
            onClick={onDisable}
          >
            Turn off saved preference
          </button>
        ) : null}
      </div>
      {status.state === "denied" || status.state === "error" ? (
        <span className="notification-error" role="status">
          {status.message}
        </span>
      ) : null}
      {saveError ? (
        <p className="notification-error" role="alert">
          {saveError}
        </p>
      ) : null}
    </section>
  );
}
