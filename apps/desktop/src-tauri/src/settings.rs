//! Typed desktop commands for the daemon's settings: local health thresholds
//! and the network values (relay, listen port, advertised addresses).
//!
//! The renderer never sends a daemon command of its own: each Tauri command
//! here validates its input, builds the one IPC command it stands for, and
//! returns the daemon's own read-back. Validation that the daemon repeats
//! (rule ids, metrics, addresses) is left to the daemon so the two cannot
//! disagree.
//!
//! Every mutation may carry the `expectedRevision` the form was loaded from.
//! The daemon refuses a stale one, so a form left open cannot overwrite a newer
//! change. A failure is returned as a [`SettingsFailure`], never a bare string,
//! because the form must render "not saved", "saved but not applied" and
//! "outcome unknown" differently.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::daemon::{self, ExchangeFailure, FailureKind};

/// Why a settings request did not complete, in the states a form distinguishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum SettingsFailure {
    /// The form was edited from a revision that is no longer stored. Nothing
    /// was written; reload and re-apply the edit.
    #[serde(rename_all = "camelCase")]
    Conflict {
        message: String,
        current_revision: Option<String>,
    },
    /// The change is stored but the running daemon did not take it. This is
    /// not a rollback: the stored value is the new one.
    #[serde(rename_all = "camelCase")]
    SavedNotApplied {
        message: String,
        revision: Option<String>,
    },
    /// The daemon refused the input or the change. Stored values are unchanged.
    Rejected { message: String },
    /// The operating system denied access to the daemon's local endpoint.
    Denied { message: String },
    /// The daemon could not be reached; nothing was sent.
    Unavailable { message: String },
    /// The request was sent and no answer came back. The change may or may not
    /// have been stored: read the settings before reporting success or retrying.
    Uncertain { message: String },
}

fn failure_text(response: &Value) -> String {
    response
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("daemon request failed")
        .to_owned()
}

fn data_text(response: &Value, key: &str) -> Option<String> {
    response.get("data")?.get(key)?.as_str().map(str::to_owned)
}

/// Sort one exchange into its data or the failure state it represents.
///
/// A read that hears nothing back is `Unavailable`, not `Uncertain`: repeating
/// a read cannot do harm, so there is no outcome to reconcile.
fn classify(
    result: Result<Value, ExchangeFailure>,
    mutation: bool,
) -> Result<Value, SettingsFailure> {
    let response = result.map_err(|failure| {
        let message = failure.message;
        match failure.kind {
            FailureKind::Denied => SettingsFailure::Denied { message },
            FailureKind::NoAnswer if mutation => SettingsFailure::Uncertain { message },
            FailureKind::NoAnswer | FailureKind::Unreachable => {
                SettingsFailure::Unavailable { message }
            }
        }
    })?;
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(response);
    }
    let message = failure_text(&response);
    Err(match response.get("code").and_then(Value::as_str) {
        Some("conflict") => SettingsFailure::Conflict {
            message,
            current_revision: data_text(&response, "current_revision"),
        },
        Some("saved_not_applied") => SettingsFailure::SavedNotApplied {
            message,
            revision: data_text(&response, "revision"),
        },
        _ => SettingsFailure::Rejected { message },
    })
}

/// The severities a threshold rule may raise. Other node states are
/// connectivity outcomes, not something an operator can configure.
const RULE_SEVERITIES: [&str; 2] = ["warning", "critical"];
const COMPARISONS: [&str; 2] = ["greater_than_or_equal", "less_than_or_equal"];

/// A partial edit of one rule. Absent fields keep the rule's current value.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AlertRuleEdit {
    pub id: String,
    pub metric: Option<String>,
    pub comparison: Option<String>,
    pub threshold: Option<f64>,
    pub consecutive_samples: Option<u32>,
    pub severity: Option<String>,
    /// The revision the form was loaded from; see the module documentation.
    pub expected_revision: Option<String>,
}

fn require_id(id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err(String::from("An alert rule id is required."));
    }
    Ok(())
}

pub(crate) fn alerts_set_command(edit: &AlertRuleEdit) -> Result<Value, String> {
    require_id(&edit.id)?;
    if let Some(threshold) = edit.threshold
        && !threshold.is_finite()
    {
        return Err(String::from("The threshold must be a finite number."));
    }
    if edit.consecutive_samples == Some(0) {
        return Err(String::from(
            "A rule needs at least one consecutive sample.",
        ));
    }
    if let Some(severity) = &edit.severity
        && !RULE_SEVERITIES.contains(&severity.as_str())
    {
        return Err(String::from("The severity must be warning or critical."));
    }
    if let Some(comparison) = &edit.comparison
        && !COMPARISONS.contains(&comparison.as_str())
    {
        return Err(String::from("Unknown comparison."));
    }
    let mut command = json!({ "command": "alerts", "alerts": "set", "id": edit.id });
    let fields = [
        ("metric", edit.metric.as_ref().map(|value| json!(value))),
        (
            "comparison",
            edit.comparison.as_ref().map(|value| json!(value)),
        ),
        ("threshold", edit.threshold.map(|value| json!(value))),
        (
            "consecutive_samples",
            edit.consecutive_samples.map(|value| json!(value)),
        ),
        ("severity", edit.severity.as_ref().map(|value| json!(value))),
    ];
    for (key, value) in fields {
        if let Some(value) = value {
            command[key] = value;
        }
    }
    with_revision(command, edit.expected_revision.as_deref())
}

/// Attach the revision the form was loaded from, refusing an empty one: an
/// empty token can never match, so it would only ever report a false conflict.
fn with_revision(mut command: Value, expected_revision: Option<&str>) -> Result<Value, String> {
    if let Some(revision) = expected_revision {
        if revision.trim().is_empty() {
            return Err(String::from("The settings revision must not be empty."));
        }
        command["expected_revision"] = json!(revision);
    }
    Ok(command)
}

pub(crate) fn alerts_rule_enabled_command(
    id: &str,
    enabled: bool,
    expected_revision: Option<&str>,
) -> Result<Value, String> {
    require_id(id)?;
    with_revision(
        json!({ "command": "alerts", "alerts": "rule_enabled", "id": id, "enabled": enabled }),
        expected_revision,
    )
}

pub(crate) fn alerts_reset_command(
    id: Option<&str>,
    expected_revision: Option<&str>,
) -> Result<Value, String> {
    let mut command = json!({ "command": "alerts", "alerts": "reset" });
    if let Some(id) = id {
        require_id(id)?;
        command["id"] = json!(id);
    }
    with_revision(command, expected_revision)
}

pub(crate) fn alerts_enabled_command(
    enabled: bool,
    expected_revision: Option<&str>,
) -> Result<Value, String> {
    with_revision(
        json!({ "command": "alerts", "alerts": "enabled", "enabled": enabled }),
        expected_revision,
    )
}

pub(crate) fn relay_set_command(
    relay_url: Option<&str>,
    ca_certificate: Option<&str>,
    expected_revision: Option<&str>,
) -> Result<Value, String> {
    if relay_url.is_some_and(|url| url.trim().is_empty()) {
        return Err(String::from(
            "A relay URL is required; clear the relay instead of saving an empty one.",
        ));
    }
    if ca_certificate.is_some_and(|path| path.trim().is_empty() || path.contains('\0')) {
        return Err(String::from("The relay CA certificate path is not usable."));
    }
    with_revision(
        json!({
            "command": "relay_set",
            "relay_url": relay_url,
            "ca_certificate": ca_certificate,
        }),
        expected_revision,
    )
}

pub(crate) fn listen_port_command(
    port: Option<u16>,
    expected_revision: Option<&str>,
) -> Result<Value, String> {
    with_revision(
        json!({ "command": "bind_port_set", "bind_port": port }),
        expected_revision,
    )
}

pub(crate) fn advertise_address_command(
    add: bool,
    address: &str,
    expected_revision: Option<&str>,
) -> Result<Value, String> {
    if address.trim().is_empty() {
        return Err(String::from("An address is required."));
    }
    let name = if add {
        "advertise_address_add"
    } else {
        "advertise_address_remove"
    };
    with_revision(
        json!({ "command": name, "address": address }),
        expected_revision,
    )
}

/// The daemon's read-back of its rules, or an error: a response without data
/// is never reported as an empty rule set.
fn alert_listing(response: &Value) -> Result<Value, String> {
    let data = response
        .get("data")
        .filter(|data| data.get("rules").is_some_and(Value::is_array))
        .ok_or_else(|| String::from("daemon alert response did not contain rules"))?;
    Ok(data.clone())
}

async fn settings_exchange(command: Value, mutation: bool) -> Result<Value, SettingsFailure> {
    classify(daemon::request_response(command).await, mutation)
}

async fn alerts_exchange(command: Value, mutation: bool) -> Result<Value, SettingsFailure> {
    let response = settings_exchange(command, mutation).await?;
    alert_listing(&response).map_err(|message| SettingsFailure::Rejected { message })
}

/// Read the stored network values, the values the running endpoint was bound
/// with, which fields wait for a restart, and the revision to edit from.
#[tauri::command]
pub(crate) async fn settings_get() -> Result<Value, SettingsFailure> {
    let response = settings_exchange(json!({ "command": "settings_get" }), false).await?;
    response
        .get("data")
        .filter(|data| data.get("network").is_some() && data.get("revision").is_some())
        .cloned()
        .ok_or_else(|| SettingsFailure::Rejected {
            message: String::from("daemon settings response did not contain the network settings"),
        })
}

async fn network_exchange(command: Result<Value, String>) -> Result<Value, SettingsFailure> {
    let command = command.map_err(|message| SettingsFailure::Rejected { message })?;
    let response = settings_exchange(command, true).await?;
    response
        .get("data")
        .cloned()
        .ok_or_else(|| SettingsFailure::Rejected {
            message: String::from("daemon settings response did not contain data"),
        })
}

#[tauri::command]
pub(crate) async fn network_set_relay(
    relay_url: Option<String>,
    ca_certificate: Option<String>,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    network_exchange(relay_set_command(
        relay_url.as_deref(),
        ca_certificate.as_deref(),
        expected_revision.as_deref(),
    ))
    .await
}

#[tauri::command]
pub(crate) async fn network_set_listen_port(
    port: Option<u16>,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    network_exchange(listen_port_command(port, expected_revision.as_deref())).await
}

#[tauri::command]
pub(crate) async fn network_add_advertise_address(
    address: String,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    network_exchange(advertise_address_command(
        true,
        &address,
        expected_revision.as_deref(),
    ))
    .await
}

#[tauri::command]
pub(crate) async fn network_remove_advertise_address(
    address: String,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    network_exchange(advertise_address_command(
        false,
        &address,
        expected_revision.as_deref(),
    ))
    .await
}

#[tauri::command]
pub(crate) async fn alerts_list() -> Result<Value, SettingsFailure> {
    alerts_exchange(json!({ "command": "alerts", "alerts": "list" }), false).await
}

#[tauri::command]
pub(crate) async fn alerts_set(edit: AlertRuleEdit) -> Result<Value, SettingsFailure> {
    let command =
        alerts_set_command(&edit).map_err(|message| SettingsFailure::Rejected { message })?;
    alerts_exchange(command, true).await
}

#[tauri::command]
pub(crate) async fn alerts_rule_enabled(
    id: String,
    enabled: bool,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    let command = alerts_rule_enabled_command(&id, enabled, expected_revision.as_deref())
        .map_err(|message| SettingsFailure::Rejected { message })?;
    alerts_exchange(command, true).await
}

#[tauri::command]
pub(crate) async fn alerts_reset(
    id: Option<String>,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    let command = alerts_reset_command(id.as_deref(), expected_revision.as_deref())
        .map_err(|message| SettingsFailure::Rejected { message })?;
    alerts_exchange(command, true).await
}

#[tauri::command]
pub(crate) async fn alerts_set_enabled(
    enabled: bool,
    expected_revision: Option<String>,
) -> Result<Value, SettingsFailure> {
    let command = alerts_enabled_command(enabled, expected_revision.as_deref())
        .map_err(|message| SettingsFailure::Rejected { message })?;
    alerts_exchange(command, true).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn edit(id: &str) -> AlertRuleEdit {
        AlertRuleEdit {
            id: id.to_owned(),
            ..AlertRuleEdit::default()
        }
    }

    #[test]
    fn an_edit_sends_only_the_fields_it_changes() {
        let command = alerts_set_command(&AlertRuleEdit {
            threshold: Some(90.0),
            ..edit("cpu_warning")
        })
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            command,
            json!({ "command": "alerts", "alerts": "set", "id": "cpu_warning", "threshold": 90.0 })
        );
    }

    #[test]
    fn invalid_edits_are_refused_before_reaching_the_daemon() {
        for bad in [
            edit(" "),
            AlertRuleEdit {
                threshold: Some(f64::NAN),
                ..edit("a")
            },
            AlertRuleEdit {
                threshold: Some(f64::INFINITY),
                ..edit("a")
            },
            AlertRuleEdit {
                consecutive_samples: Some(0),
                ..edit("a")
            },
            AlertRuleEdit {
                severity: Some("offline".into()),
                ..edit("a")
            },
            AlertRuleEdit {
                comparison: Some("equal".into()),
                ..edit("a")
            },
        ] {
            assert!(alerts_set_command(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn reset_targets_one_rule_or_all_of_them() {
        assert_eq!(
            alerts_reset_command(None, None).unwrap_or_default(),
            json!({ "command": "alerts", "alerts": "reset" })
        );
        assert_eq!(
            alerts_reset_command(Some("disk"), None).unwrap_or_default(),
            json!({ "command": "alerts", "alerts": "reset", "id": "disk" })
        );
        assert!(alerts_reset_command(Some(""), None).is_err());
    }

    #[test]
    fn a_response_without_rules_is_an_error_not_an_empty_list() {
        assert!(alert_listing(&json!({ "ok": true })).is_err());
        assert!(alert_listing(&json!({ "ok": true, "data": {} })).is_err());
        let listing = json!({ "alerts_enabled": true, "rules": [] });
        assert_eq!(
            alert_listing(&json!({ "ok": true, "data": listing })).ok(),
            Some(listing)
        );
    }

    #[test]
    fn unknown_edit_fields_are_rejected() {
        let parsed = serde_json::from_value::<AlertRuleEdit>(json!({ "id": "a", "shell": "x" }));
        assert!(parsed.is_err());
    }

    fn exchange_failure(kind: FailureKind) -> ExchangeFailure {
        ExchangeFailure {
            kind,
            message: String::from("transport"),
        }
    }

    #[test]
    fn a_revision_is_sent_only_when_the_form_has_one() {
        let without = listen_port_command(Some(4000), None).unwrap_or_default();
        assert_eq!(
            without,
            json!({ "command": "bind_port_set", "bind_port": 4000 })
        );
        let with = listen_port_command(Some(4000), Some("abc")).unwrap_or_default();
        assert_eq!(with["expected_revision"], json!("abc"));
        assert!(listen_port_command(Some(4000), Some(" ")).is_err());
    }

    #[test]
    fn clearing_a_setting_is_sent_as_null_not_dropped() {
        assert_eq!(
            listen_port_command(None, None).unwrap_or_default(),
            json!({ "command": "bind_port_set", "bind_port": null })
        );
        assert_eq!(
            relay_set_command(None, None, None).unwrap_or_default(),
            json!({ "command": "relay_set", "relay_url": null, "ca_certificate": null })
        );
    }

    #[test]
    fn unusable_network_input_is_refused_before_reaching_the_daemon() {
        assert!(relay_set_command(Some(" "), None, None).is_err());
        assert!(relay_set_command(Some("https://relay.example.test"), Some(""), None).is_err());
        assert!(advertise_address_command(true, " ", None).is_err());
        assert_eq!(
            advertise_address_command(false, "203.0.113.7:4000", None).unwrap_or_default(),
            json!({ "command": "advertise_address_remove", "address": "203.0.113.7:4000" })
        );
    }

    #[test]
    fn a_stale_edit_is_reported_as_a_conflict_with_the_current_revision() {
        let response = json!({
            "ok": false,
            "error": "changed",
            "code": "conflict",
            "data": { "current_revision": "r2" }
        });
        assert_eq!(
            classify(Ok(response), true),
            Err(SettingsFailure::Conflict {
                message: String::from("changed"),
                current_revision: Some(String::from("r2")),
            })
        );
    }

    #[test]
    fn a_stored_but_unapplied_change_is_not_a_plain_failure() {
        let response = json!({
            "ok": false,
            "error": "saved but the sampler is not running",
            "code": "saved_not_applied",
            "data": { "revision": "r3" }
        });
        assert_eq!(
            classify(Ok(response), true),
            Err(SettingsFailure::SavedNotApplied {
                message: String::from("saved but the sampler is not running"),
                revision: Some(String::from("r3")),
            })
        );
    }

    #[test]
    fn a_refusal_without_a_code_is_rejected_with_its_reason() {
        let response = json!({ "ok": false, "error": "port 0 is not a stable port" });
        assert_eq!(
            classify(Ok(response), true),
            Err(SettingsFailure::Rejected {
                message: String::from("port 0 is not a stable port")
            })
        );
        // A response that does not say it succeeded is never a success.
        assert!(classify(Ok(json!({})), true).is_err());
    }

    #[test]
    fn transport_failures_keep_denied_unavailable_and_uncertain_apart() {
        assert!(matches!(
            classify(Err(exchange_failure(FailureKind::Denied)), true),
            Err(SettingsFailure::Denied { .. })
        ));
        assert!(matches!(
            classify(Err(exchange_failure(FailureKind::Unreachable)), true),
            Err(SettingsFailure::Unavailable { .. })
        ));
        // After the request was written, a mutation's outcome is unknown ...
        assert!(matches!(
            classify(Err(exchange_failure(FailureKind::NoAnswer)), true),
            Err(SettingsFailure::Uncertain { .. })
        ));
        // ... but a read can simply be repeated.
        assert!(matches!(
            classify(Err(exchange_failure(FailureKind::NoAnswer)), false),
            Err(SettingsFailure::Unavailable { .. })
        ));
    }

    #[test]
    fn failures_serialize_with_a_state_tag_the_renderer_can_switch_on() {
        let value = serde_json::to_value(SettingsFailure::Conflict {
            message: String::from("m"),
            current_revision: Some(String::from("r")),
        })
        .unwrap_or_default();
        assert_eq!(
            value,
            json!({ "state": "conflict", "message": "m", "currentRevision": "r" })
        );
        let value = serde_json::to_value(SettingsFailure::SavedNotApplied {
            message: String::from("m"),
            revision: None,
        })
        .unwrap_or_default();
        assert_eq!(value["state"], json!("saved_not_applied"));
    }
}
