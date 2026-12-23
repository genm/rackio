import { describe, expect, it } from "vitest";

import {
  describeRule,
  metricInfo,
  parseDraft,
  resetScope,
  sourceLabel,
  windowDuration,
} from "./alerts-model";
import type { AlertListing, AlertRule } from "./types";

const rule = (overrides: Partial<AlertRule> = {}): AlertRule => ({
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

describe("windowDuration", () => {
  it("derives the duration from the daemon's sample interval without rounding", () => {
    expect(windowDuration(3, 2)).toBe("6 s");
    expect(windowDuration(30, 2)).toBe("1 min");
    expect(windowDuration(45, 2)).toBe("1 min 30 s");
    expect(windowDuration(150, 2)).toBe("5 min");
    expect(windowDuration(3, 5)).toBe("15 s");
  });
});

describe("describeRule", () => {
  it("states metric, comparison, unit and sustained window", () => {
    expect(describeRule(rule(), 2)).toBe(
      "Warning when disk usage is at or above 90 % for 3 samples (nominally 6 s)",
    );
  });

  it("keeps acronyms intact", () => {
    const cpu = rule({ id: "cpu", metric: "cpu_percent", consecutive_samples: 150 });
    expect(describeRule(cpu, 2)).toContain("when CPU usage is at or above 90 %");
  });

  it("keeps the hardware-relative temperature wording", () => {
    const headroom = rule({
      id: "temperature-headroom-warning",
      metric: "temperature_headroom_celsius",
      comparison: "less_than_or_equal",
      threshold: 5,
      consecutive_samples: 15,
    });
    expect(describeRule(headroom, 2)).toContain("temperature headroom is at or below 5 °C");
    expect(metricInfo("temperature_headroom_celsius").note).toMatch(/hardware publishes/);
  });

  it("shows an unknown metric by its id instead of renaming it", () => {
    expect(metricInfo("gpu_percent")).toEqual({
      label: "gpu_percent",
      phrase: "gpu_percent",
      unit: "",
    });
  });
});

describe("parseDraft", () => {
  it("accepts a finite threshold and a whole sample count", () => {
    expect(parseDraft({ threshold: " 85.5 ", consecutiveSamples: "4" })).toEqual({
      ok: true,
      threshold: 85.5,
      consecutiveSamples: 4,
    });
  });

  it("refuses non-finite, empty and non-numeric thresholds", () => {
    for (const threshold of ["", " ", "abc", "NaN", "Infinity", "-Infinity"]) {
      expect(parseDraft({ threshold, consecutiveSamples: "3" }).ok).toBe(false);
    }
  });

  it("refuses a sample count it would have to round or that cannot fire", () => {
    for (const consecutiveSamples of ["", "0", "-1", "2.5", "x"]) {
      expect(parseDraft({ threshold: "90", consecutiveSamples }).ok).toBe(false);
    }
  });
});

describe("source and reset scope", () => {
  const listing = (rules: AlertRule[]): AlertListing => ({
    revision: "r1",
    alerts_enabled: true,
    sample_interval_seconds: 2,
    rules,
  });

  it("tells a customized shipped rule from the user's own rule", () => {
    expect(sourceLabel(rule())).toBe("Built-in");
    expect(sourceLabel(rule({ source: "configured" }))).toBe("Customized");
    expect(sourceLabel(rule({ source: "configured", shipped: false }))).toBe("Custom rule");
  });

  it("previews that a reset restores shipped rules and deletes custom ones", () => {
    const scope = resetScope(
      listing([
        rule(),
        rule({ id: "a", source: "configured" }),
        rule({ id: "mine", source: "configured", shipped: false }),
      ]),
    );
    expect(scope.restore.map((entry) => entry.id)).toEqual(["a"]);
    expect(scope.remove.map((entry) => entry.id)).toEqual(["mine"]);
  });

  it("has nothing to reset when no rule is configured", () => {
    expect(resetScope(listing([rule()]))).toEqual({ restore: [], remove: [] });
  });
});
