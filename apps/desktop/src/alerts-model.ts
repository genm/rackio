import type { AlertComparison, AlertListing, AlertRule } from "./types";

interface MetricInfo {
  label: string;
  /** How the metric reads inside a sentence ("when CPU usage is ..."). */
  phrase: string;
  unit: string;
  /** Extra wording a rule on this metric needs to be read correctly. */
  note?: string;
}

const METRICS: Record<string, MetricInfo> = {
  cpu_percent: { label: "CPU usage", phrase: "CPU usage", unit: "%" },
  memory_percent: { label: "Memory usage", phrase: "memory usage", unit: "%" },
  disk_percent: { label: "Disk usage", phrase: "disk usage", unit: "%" },
  temperature_headroom_celsius: {
    label: "Temperature headroom",
    phrase: "temperature headroom",
    unit: "°C",
    note: "Measured against the limit this machine's hardware publishes, not an absolute temperature. A machine whose operating system publishes no limit does not evaluate this rule.",
  },
  temperature_celsius: {
    label: "Hottest sensor",
    phrase: "hottest sensor temperature",
    unit: "°C",
  },
};

/** A metric this build does not know is shown by its id, never relabelled. */
export function metricInfo(metric: string): MetricInfo {
  return METRICS[metric] ?? { label: metric, phrase: metric, unit: "" };
}

export function comparisonText(comparison: AlertComparison): string {
  return comparison === "less_than_or_equal" ? "at or below" : "at or above";
}

/**
 * The nominal duration of `samples` consecutive samples, without rounding. A
 * delayed reading makes the real window longer, so callers must not present it
 * as a guarantee.
 */
export function windowDuration(samples: number, intervalSeconds: number): string {
  const total = samples * intervalSeconds;
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  if (minutes === 0) return `${seconds} s`;
  return seconds === 0 ? `${minutes} min` : `${minutes} min ${seconds} s`;
}

export function formatValue(value: number, unit: string): string {
  return unit === "" ? String(value) : `${value} ${unit}`;
}

export function severityText(severity: AlertRule["severity"]): string {
  return severity === "critical" ? "Critical" : "Warning";
}

export function describeRule(rule: AlertRule, intervalSeconds: number): string {
  const metric = metricInfo(rule.metric);
  return `${severityText(rule.severity)} when ${metric.phrase} is ${comparisonText(
    rule.comparison,
  )} ${formatValue(rule.threshold, metric.unit)} for ${rule.consecutive_samples} ${
    rule.consecutive_samples === 1 ? "sample" : "samples"
  } (nominally ${windowDuration(rule.consecutive_samples, intervalSeconds)})`;
}

export type SourceLabel = "Built-in" | "Customized" | "Custom rule";

export function sourceLabel(rule: AlertRule): SourceLabel {
  if (rule.source === "built_in") return "Built-in";
  return rule.shipped ? "Customized" : "Custom rule";
}

export interface RuleDraft {
  threshold: string;
  consecutiveSamples: string;
}

export function draftFor(rule: AlertRule): RuleDraft {
  return {
    threshold: String(rule.threshold),
    consecutiveSamples: String(rule.consecutive_samples),
  };
}

export type ParsedDraft =
  | { ok: true; threshold: number; consecutiveSamples: number }
  | { ok: false; error: string };

/**
 * Parse what the user typed, refusing anything the daemon would also refuse so
 * the form can say why before sending. A value is never coerced: "1e2" is a
 * number, "" and "abc" are not, and a fractional sample count is rejected
 * rather than rounded into a different rule.
 */
export function parseDraft(draft: RuleDraft): ParsedDraft {
  const thresholdText = draft.threshold.trim();
  const threshold = Number(thresholdText);
  if (thresholdText === "" || !Number.isFinite(threshold)) {
    return { ok: false, error: "Enter the threshold as a finite number." };
  }
  const samplesText = draft.consecutiveSamples.trim();
  const samples = Number(samplesText);
  if (samplesText === "" || !Number.isInteger(samples) || samples < 1) {
    return { ok: false, error: "Enter a whole number of samples, at least 1." };
  }
  return { ok: true, threshold, consecutiveSamples: samples };
}

export interface ResetScope {
  /** Rackio's own rules that will return to their shipped level. */
  restore: AlertRule[];
  /** The user's own rules, which a reset deletes. */
  remove: AlertRule[];
}

/** What resetting every override would change, so it can be confirmed first. */
export function resetScope(listing: AlertListing): ResetScope {
  const configured = listing.rules.filter((rule) => rule.source === "configured");
  return {
    restore: configured.filter((rule) => rule.shipped),
    remove: configured.filter((rule) => !rule.shipped),
  };
}
