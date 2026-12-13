import {
  fetchAlerts,
  resetAlerts,
  setAlertRule,
  setAlertRuleEnabled,
  setAlertsEnabled,
} from "./desktop-client";
import type { AlertListing, AlertRuleEdit } from "./types";

/**
 * What the Alerts settings need from the daemon. Injected so the editor can be
 * tested against fixtures; every real call is one typed Tauri command, and a
 * rejection is a `SettingsFailure`.
 */
export interface AlertsApi {
  load(): Promise<AlertListing>;
  setRule(edit: AlertRuleEdit): Promise<AlertListing>;
  setRuleEnabled(id: string, enabled: boolean, expectedRevision: string): Promise<AlertListing>;
  reset(id: string | undefined, expectedRevision: string): Promise<AlertListing>;
  setEvaluation(enabled: boolean, expectedRevision: string): Promise<AlertListing>;
}

export const desktopAlertsApi: AlertsApi = {
  load: fetchAlerts,
  setRule: setAlertRule,
  setRuleEnabled: setAlertRuleEnabled,
  reset: resetAlerts,
  setEvaluation: setAlertsEnabled,
};
