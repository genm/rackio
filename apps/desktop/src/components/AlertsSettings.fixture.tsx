import { useMemo } from "react";

import type { AlertsApi } from "../alerts-api";
import type { AlertListing, AlertRule, SettingsFailure } from "../types";
import { AlertsSettings } from "./AlertsSettings";

export type Scenario =
  | "ok"
  | "conflict"
  | "saved_not_applied"
  | "uncertain"
  | "rejected"
  | "denied"
  | "load_failure";

declare global {
  interface Window {
    __alertCalls: { method: string; args: unknown[] }[];
  }
}

const rule = (overrides: Partial<AlertRule>): AlertRule => ({
  id: "disk-capacity-warning",
  metric: "disk_percent",
  comparison: "greater_than_or_equal",
  threshold: 90,
  consecutive_samples: 3,
  severity: "warning",
  enabled: true,
  source: "built_in",
  shipped: true,
  ...overrides,
});

const initial = (): AlertListing => ({
  revision: "r1",
  alerts_enabled: true,
  sample_interval_seconds: 2,
  rules: [
    rule({}),
    rule({ id: "cpu-saturation-warning", metric: "cpu_percent", consecutive_samples: 150 }),
    rule({
      id: "temperature-headroom-warning",
      metric: "temperature_headroom_celsius",
      comparison: "less_than_or_equal",
      threshold: 5,
      consecutive_samples: 15,
    }),
    rule({
      id: "memory-pressure-warning",
      metric: "memory_percent",
      threshold: 85,
      consecutive_samples: 30,
      source: "configured",
    }),
    rule({
      id: "my-disk",
      metric: "disk_percent",
      threshold: 70,
      source: "configured",
      shipped: false,
      enabled: false,
    }),
  ],
});

const FAILURES: Record<string, SettingsFailure> = {
  conflict: { state: "conflict", message: "the configuration changed", currentRevision: "r9" },
  saved_not_applied: {
    state: "saved_not_applied",
    message: "sampler is not running",
    revision: "r2",
  },
  uncertain: { state: "uncertain", message: "daemon did not respond within 3 seconds" },
  rejected: { state: "rejected", message: "threshold is out of range" },
  denied: { state: "denied", message: "permission denied" },
};

/** An in-browser stand-in for the daemon, so the editor is tested without IPC. */
export function fakeApi(scenario: Scenario): AlertsApi {
  let stored = initial();
  let revision = 1;
  const record = (method: string, ...args: unknown[]) => {
    (window.__alertCalls ??= []).push({ method, args });
  };
  const commit = (change: (listing: AlertListing) => AlertListing): AlertListing => {
    revision += 1;
    stored = { ...change(stored), revision: `r${revision}` };
    return stored;
  };
  const mutate = async (change: (listing: AlertListing) => AlertListing) => {
    if (scenario in FAILURES) {
      // A failure after the daemon stored the change, except for the ones that
      // by definition stored nothing.
      if (scenario === "saved_not_applied" || scenario === "uncertain") commit(change);
      throw FAILURES[scenario];
    }
    return commit(change);
  };
  const replace = (id: string, patch: Partial<AlertRule>) => (listing: AlertListing) => ({
    ...listing,
    rules: listing.rules.map((entry) => (entry.id === id ? { ...entry, ...patch } : entry)),
  });
  return {
    async load() {
      record("load");
      if (scenario === "load_failure") throw FAILURES.denied;
      return stored;
    },
    async setRule(edit) {
      record("setRule", edit);
      return mutate(
        replace(edit.id, {
          threshold: edit.threshold,
          consecutive_samples: edit.consecutiveSamples,
          source: "configured",
        }),
      );
    },
    async setRuleEnabled(id, enabled, expectedRevision) {
      record("setRuleEnabled", id, enabled, expectedRevision);
      return mutate(replace(id, { enabled }));
    },
    async reset(id, expectedRevision) {
      record("reset", id, expectedRevision);
      return mutate((listing) => ({
        ...listing,
        rules: listing.rules
          .filter(
            (entry) =>
              !(
                entry.source === "configured" &&
                !entry.shipped &&
                (id === undefined || entry.id === id)
              ),
          )
          .map((entry) =>
            entry.source === "configured" && (id === undefined || entry.id === id)
              ? { ...entry, source: "built_in" as const }
              : entry,
          ),
      }));
    },
    async setEvaluation(enabled, expectedRevision) {
      record("setEvaluation", enabled, expectedRevision);
      return mutate((listing) => ({ ...listing, alerts_enabled: enabled }));
    },
  };
}

export function AlertsSettingsFixture({ scenario }: { scenario: Scenario }) {
  const api = useMemo(() => {
    window.__alertCalls = [];
    return fakeApi(scenario);
  }, [scenario]);
  return <AlertsSettings api={api} />;
}
