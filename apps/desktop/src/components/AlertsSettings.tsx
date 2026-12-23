import { useCallback, useEffect, useState } from "react";

import type { AlertsApi } from "../alerts-api";
import {
  type RuleDraft,
  comparisonText,
  describeRule,
  draftFor,
  metricInfo,
  parseDraft,
  resetScope,
  sourceLabel,
  windowDuration,
} from "../alerts-model";
import { describeSettingsFailure } from "../settings-failure";
import type { AlertListing, AlertRule } from "../types";

type Notice =
  | { kind: "ok"; text: string }
  | { kind: "warning"; text: string; reload?: boolean }
  | { kind: "error"; text: string };

type Phase =
  | { state: "loading" }
  | { state: "failed"; message: string }
  | { state: "ready"; listing: AlertListing };

/**
 * Settings → Alerts: this machine's health-threshold rules.
 *
 * Only this machine is editable: a remote machine's rules belong to that
 * machine and are not part of the read-only monitoring protocol. The form never
 * invents rules; when the daemon cannot be read it says so and shows none.
 */
export function AlertsSettings({ api }: { api: AlertsApi }) {
  const [phase, setPhase] = useState<Phase>({ state: "loading" });
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [editing, setEditing] = useState<{ id: string; draft: RuleDraft } | null>(null);
  const [confirmingReset, setConfirmingReset] = useState(false);

  const load = useCallback(async () => {
    setPhase({ state: "loading" });
    try {
      setPhase({ state: "ready", listing: await api.load() });
    } catch (error) {
      setPhase({ state: "failed", message: describeSettingsFailure(error).message });
    }
  }, [api]);

  useEffect(() => {
    void load();
  }, [load]);

  if (phase.state === "loading") {
    return <p role="status">Loading this machine&apos;s alert rules…</p>;
  }
  if (phase.state === "failed") {
    return (
      <section aria-label="Alert rules">
        <p role="alert">Alert rules could not be read: {phase.message}</p>
        <button type="button" className="secondary-button" onClick={() => void load()}>
          Try again
        </button>
      </section>
    );
  }

  const { listing } = phase;
  const interval = listing.sample_interval_seconds;

  /**
   * Run one change against the revision the form shows. Whatever the outcome,
   * the open edit is kept unless the change took effect, so a failure never
   * discards what the user typed.
   */
  const apply = async (
    change: (revision: string) => Promise<AlertListing>,
    done: string,
  ): Promise<boolean> => {
    setBusy(true);
    setNotice(null);
    try {
      setPhase({ state: "ready", listing: await change(listing.revision) });
      setNotice({ kind: "ok", text: done });
      return true;
    } catch (error) {
      const failure = describeSettingsFailure(error);
      switch (failure.recovery) {
        case "reload_and_reapply":
          setNotice({
            kind: "warning",
            reload: true,
            text: `Not saved: these rules were changed elsewhere, for example with the rackio CLI. Reload to see the current rules, then make your change again. ${failure.message}`,
          });
          break;
        case "restart_daemon":
          // The change is stored, so show what is stored rather than the old rules.
          await refresh();
          setNotice({
            kind: "warning",
            text: `Saved, but the running daemon did not apply it, so health is still evaluated with the previous rules. Restart the Rackio daemon to apply it. ${failure.message}`,
          });
          break;
        case "read_back":
          await refresh();
          setNotice({
            kind: "warning",
            text: "The daemon did not answer, so it is not known whether the change was stored. The rules below were read back from the daemon; check them before trying again.",
          });
          break;
        case "check_access":
          setNotice({
            kind: "error",
            text: `Not saved: access to the daemon was denied. ${failure.message}`,
          });
          break;
        case "retry_later":
          setNotice({
            kind: "error",
            text: `Not saved: the daemon could not be reached. ${failure.message}`,
          });
          break;
        case "fix_input":
          setNotice({ kind: "error", text: `Not saved: ${failure.message}` });
          break;
      }
      return false;
    } finally {
      setBusy(false);
    }
  };

  const refresh = async () => {
    try {
      setPhase({ state: "ready", listing: await api.load() });
    } catch {
      // Keep the rules on screen; the notice already says the outcome is unknown.
    }
  };

  const saveEdit = async (rule: AlertRule) => {
    if (editing === null) return;
    const parsed = parseDraft(editing.draft);
    if (!parsed.ok) return;
    const saved = await apply(
      (expectedRevision) =>
        api.setRule({
          id: rule.id,
          threshold: parsed.threshold,
          consecutiveSamples: parsed.consecutiveSamples,
          expectedRevision,
        }),
      `Saved and applied to ${rule.id}.`,
    );
    if (saved) setEditing(null);
  };

  const scope = resetScope(listing);
  const nothingToReset = scope.restore.length + scope.remove.length === 0;

  return (
    <section className="alerts-settings" aria-label="Alert rules">
      <header>
        <h2>
          Alert rules <span className="scope-badge">This machine</span>
        </h2>
        <p>
          These rules decide this machine&apos;s own warning and critical state. Rules for a remote
          machine are managed on that machine, with its Rackio app or the <code>rackio alerts</code>{" "}
          command.
        </p>
      </header>

      {notice !== null ? (
        <p role={notice.kind === "error" ? "alert" : "status"} className={`notice ${notice.kind}`}>
          {notice.text}{" "}
          {notice.kind === "warning" && notice.reload ? (
            <button
              type="button"
              className="secondary-button"
              onClick={() => {
                setEditing(null);
                setNotice(null);
                void load();
              }}
            >
              Reload rules
            </button>
          ) : null}
        </p>
      ) : null}

      <label className="evaluation-switch">
        <input
          type="checkbox"
          checked={listing.alerts_enabled}
          disabled={busy}
          onChange={(event) =>
            void apply(
              (revision) => api.setEvaluation(event.target.checked, revision),
              event.target.checked ? "Threshold evaluation is on." : "Threshold evaluation is off.",
            )
          }
        />
        Evaluate health thresholds on this machine
      </label>
      <p className="hint">
        Turning this off stops warning and critical alerts from the rules below. Offline,
        unauthorized and degraded states are still reported. Desktop notifications are a separate
        setting in General: turning them off does not change this machine&apos;s health.
      </p>

      <ul className="alert-rules">
        {listing.rules.map((rule) => {
          const metric = metricInfo(rule.metric);
          const isEditing = editing?.id === rule.id;
          const parsed = isEditing ? parseDraft(editing.draft) : null;
          return (
            <li key={rule.id} className={rule.enabled ? "" : "rule-disabled"}>
              <div className="rule-heading">
                <strong>{rule.id}</strong>
                <span className="source-badge">{sourceLabel(rule)}</span>
                {rule.enabled ? null : <span className="source-badge">Off</span>}
              </div>
              <p>{describeRule(rule, interval)}</p>
              {metric.note !== undefined ? <p className="hint">{metric.note}</p> : null}

              {isEditing ? (
                <form
                  className="rule-edit"
                  onSubmit={(event) => {
                    event.preventDefault();
                    void saveEdit(rule);
                  }}
                >
                  <label>
                    {`Threshold, ${comparisonText(rule.comparison)}${
                      metric.unit === "" ? "" : ` (${metric.unit})`
                    }`}
                    <input
                      inputMode="decimal"
                      value={editing.draft.threshold}
                      onChange={(event) =>
                        setEditing({
                          id: rule.id,
                          draft: { ...editing.draft, threshold: event.target.value },
                        })
                      }
                    />
                  </label>
                  <label>
                    Consecutive samples
                    <input
                      inputMode="numeric"
                      value={editing.draft.consecutiveSamples}
                      onChange={(event) =>
                        setEditing({
                          id: rule.id,
                          draft: { ...editing.draft, consecutiveSamples: event.target.value },
                        })
                      }
                    />
                  </label>
                  {parsed?.ok ? (
                    <p className="hint">
                      Every sample in the run must meet the condition: nominally{" "}
                      {windowDuration(parsed.consecutiveSamples, interval)} at one sample every{" "}
                      {interval} s, longer if readings are delayed.
                    </p>
                  ) : (
                    <p role="alert" className="notice error">
                      {parsed?.error}
                    </p>
                  )}
                  <button type="submit" disabled={busy || !parsed?.ok}>
                    Save rule
                  </button>
                  <button
                    type="button"
                    className="secondary-button"
                    disabled={busy}
                    onClick={() => setEditing(null)}
                  >
                    Cancel
                  </button>
                </form>
              ) : (
                <div className="rule-actions">
                  <button
                    type="button"
                    className="secondary-button"
                    disabled={busy}
                    aria-label={`Edit ${rule.id}`}
                    onClick={() => setEditing({ id: rule.id, draft: draftFor(rule) })}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    className="secondary-button"
                    aria-pressed={rule.enabled}
                    aria-label={rule.enabled ? `Turn off ${rule.id}` : `Turn on ${rule.id}`}
                    disabled={busy}
                    onClick={() =>
                      void apply(
                        (revision) => api.setRuleEnabled(rule.id, !rule.enabled, revision),
                        rule.enabled ? `${rule.id} is off.` : `${rule.id} is on.`,
                      )
                    }
                  >
                    {rule.enabled ? "Turn off" : "Turn on"}
                  </button>
                  {rule.source === "configured" ? (
                    <button
                      type="button"
                      className="secondary-button"
                      disabled={busy}
                      aria-label={rule.shipped ? `Restore ${rule.id}` : `Remove ${rule.id}`}
                      onClick={() =>
                        void apply(
                          (revision) => api.reset(rule.id, revision),
                          rule.shipped
                            ? `${rule.id} is back to its built-in level.`
                            : `${rule.id} was removed.`,
                        )
                      }
                    >
                      {rule.shipped ? "Restore" : "Remove"}
                    </button>
                  ) : null}
                </div>
              )}
            </li>
          );
        })}
      </ul>

      {confirmingReset ? (
        <div role="group" aria-label="Confirm reset" className="notice warning">
          <p>
            Reset every rule change on this machine? {scope.restore.length} built-in{" "}
            {scope.restore.length === 1 ? "rule returns" : "rules return"} to the shipped level
            {scope.remove.length > 0
              ? ` and ${scope.remove.length} custom ${
                  scope.remove.length === 1 ? "rule is" : "rules are"
                } deleted (${scope.remove.map((rule) => rule.id).join(", ")})`
              : ""}
            .
          </p>
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              void apply(
                (revision) => api.reset(undefined, revision),
                "All rule changes were reset.",
              ).then(() => setConfirmingReset(false))
            }
          >
            Confirm reset
          </button>
          <button
            type="button"
            className="secondary-button"
            onClick={() => setConfirmingReset(false)}
          >
            Keep my rules
          </button>
        </div>
      ) : (
        <button
          type="button"
          className="secondary-button"
          disabled={busy || nothingToReset}
          onClick={() => setConfirmingReset(true)}
        >
          Reset all changes…
        </button>
      )}
    </section>
  );
}
