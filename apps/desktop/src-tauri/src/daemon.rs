//! Bounded OS-local IPC between the Tauri viewer and its long-lived agent.

use std::time::Duration;

/// A wedged daemon — one that accepts the local connection but never answers —
/// must be reported as unavailable rather than leaving the last healthy
/// snapshot on screen. Both the React dashboard and the tray monitor poll every
/// two seconds and schedule the next poll only after the current request
/// settles, so the bound has to be shorter than two poll intervals (4s) for a
/// stall to surface before a second poll would have been due. Three seconds
/// still leaves room for a slow but live answer on a loaded machine.
const DAEMON_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

use std::sync::atomic::{AtomicBool, Ordering};

/// Why a local exchange produced no daemon response.
///
/// The kind matters to a settings form: only `NoAnswer` happens after the
/// request was written, so only then might the daemon have acted on it. The
/// other two mean nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureKind {
    /// The OS refused access to the daemon's local endpoint.
    Denied,
    /// The endpoint could not be reached; the request was never written.
    Unreachable,
    /// The request was written but no usable answer came back (timeout,
    /// closed connection, unreadable reply). The outcome is unknown.
    NoAnswer,
}

#[derive(Debug)]
pub(crate) struct ExchangeFailure {
    pub(crate) kind: FailureKind,
    pub(crate) message: String,
}

impl ExchangeFailure {
    fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Run one bounded exchange and return the daemon's full response, whether it
/// reported success or not, so callers can read `code` and `data` off a
/// refusal. A transport failure is returned as an [`ExchangeFailure`].
pub(crate) async fn request_response(
    command: serde_json::Value,
) -> Result<serde_json::Value, ExchangeFailure> {
    let sent = AtomicBool::new(false);
    bounded_exchange(exchange(command, &sent), &sent).await
}

/// Bound every local IPC exchange. Returning an explicit timeout error is what
/// drives the tray monitor into its `daemon_unavailable` branch and lets the
/// React poll reschedule from its `finally`.
pub(crate) async fn request(
    command: serde_json::Value,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let response = request_response(command)
        .await
        .map_err(|failure| failure.message)?;
    refused_as_error(response).map_err(Into::into)
}

/// A response the daemon marked unsuccessful, as the plain error string every
/// monitoring caller expects.
fn refused_as_error(response: serde_json::Value) -> Result<serde_json::Value, String> {
    if response
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(response);
    }
    Err(response
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("daemon request failed")
        .to_owned())
}

async fn bounded_exchange<F>(
    exchange: F,
    sent: &AtomicBool,
) -> Result<serde_json::Value, ExchangeFailure>
where
    F: Future<Output = Result<serde_json::Value, ExchangeFailure>>,
{
    match tokio::time::timeout(DAEMON_REQUEST_TIMEOUT, exchange).await {
        Ok(response) => response,
        Err(_) => Err(ExchangeFailure::new(
            // A request that was already written may still be running in the
            // daemon, so a timeout after the write is not a refusal.
            if sent.load(Ordering::SeqCst) {
                FailureKind::NoAnswer
            } else {
                FailureKind::Unreachable
            },
            format!(
                "daemon did not respond within {} seconds",
                DAEMON_REQUEST_TIMEOUT.as_secs()
            ),
        )),
    }
}

#[cfg(unix)]
async fn exchange(
    command: serde_json::Value,
    sent: &AtomicBool,
) -> Result<serde_json::Value, ExchangeFailure> {
    use directories::ProjectDirs;
    use tokio::{
        io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
        net::UnixStream,
    };

    let unreachable = |message: String| ExchangeFailure::new(FailureKind::Unreachable, message);
    let no_answer = |error: &dyn std::fmt::Display| {
        ExchangeFailure::new(FailureKind::NoAnswer, error.to_string())
    };
    let dirs = ProjectDirs::from("dev", "rackio", "rackio")
        .ok_or_else(|| unreachable(String::from("OS application directories are unavailable")))?;
    let state_dir = dirs.state_dir().unwrap_or_else(|| dirs.data_local_dir());
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("RACKIO_SOCKET") {
        candidates.push(std::path::PathBuf::from(path));
    }
    #[cfg(target_os = "linux")]
    candidates.push(std::path::PathBuf::from("/run/rackio/agent.sock"));
    #[cfg(target_os = "macos")]
    candidates.push(std::path::PathBuf::from(
        "/Library/Application Support/Rackio/run/agent.sock",
    ));
    candidates.push(state_dir.join("agent.sock"));
    let mut last_error = None;
    let mut denied = false;
    let mut connected = None;
    for candidate in candidates {
        match UnixStream::connect(&candidate).await {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(error) => {
                denied |= error.kind() == std::io::ErrorKind::PermissionDenied;
                last_error = Some((candidate, error));
            }
        }
    }
    let Some(stream) = connected else {
        let message = match last_error {
            Some((path, error)) => {
                format!("daemon is not reachable at {}: {error}", path.display())
            }
            None => String::from("no local daemon socket was configured"),
        };
        return Err(ExchangeFailure::new(
            if denied {
                FailureKind::Denied
            } else {
                FailureKind::Unreachable
            },
            message,
        ));
    };
    let (read, mut write) = stream.into_split();
    let mut request =
        serde_json::to_vec(&command).map_err(|error| unreachable(error.to_string()))?;
    request.push(b'\n');
    // From the first byte on the daemon may act, so a failure from here is
    // never reported as "nothing happened".
    sent.store(true, Ordering::SeqCst);
    write
        .write_all(&request)
        .await
        .map_err(|error| no_answer(&error))?;
    let mut lines = BufReader::new(read).lines();
    let line = lines
        .next_line()
        .await
        .map_err(|error| no_answer(&error))?
        .ok_or_else(|| no_answer(&"daemon closed the local connection without a response"))?;
    serde_json::from_str(&line).map_err(|error| no_answer(&error))
}

#[cfg(windows)]
async fn exchange(
    command: serde_json::Value,
    sent: &AtomicBool,
) -> Result<serde_json::Value, ExchangeFailure> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let unreachable = |message: String| ExchangeFailure::new(FailureKind::Unreachable, message);
    let no_answer = |error: &dyn std::fmt::Display| {
        ExchangeFailure::new(FailureKind::NoAnswer, error.to_string())
    };
    let pipe_name = rackio_windows_ipc::configured_pipe_name()
        .map_err(|error| unreachable(error.to_string()))?;
    let stream = rackio_windows_ipc::connect_client(&pipe_name)
        .await
        .map_err(|error| {
            ExchangeFailure::new(
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    FailureKind::Denied
                } else {
                    FailureKind::Unreachable
                },
                error.to_string(),
            )
        })?;
    let (read, mut write) = tokio::io::split(stream);
    let mut request =
        serde_json::to_vec(&command).map_err(|error| unreachable(error.to_string()))?;
    request.push(b'\n');
    sent.store(true, Ordering::SeqCst);
    write
        .write_all(&request)
        .await
        .map_err(|error| no_answer(&error))?;
    let mut lines = BufReader::new(read).lines();
    let line = lines
        .next_line()
        .await
        .map_err(|error| no_answer(&error))?
        .ok_or_else(|| no_answer(&"daemon closed the local connection without a response"))?;
    serde_json::from_str(&line).map_err(|error| no_answer(&error))
}

#[cfg(not(any(unix, windows)))]
async fn exchange(
    _command: serde_json::Value,
    _sent: &AtomicBool,
) -> Result<serde_json::Value, ExchangeFailure> {
    Err(ExchangeFailure::new(
        FailureKind::Unreachable,
        "local daemon IPC is unsupported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{DAEMON_REQUEST_TIMEOUT, FailureKind, bounded_exchange, refused_as_error};

    /// A daemon that accepts the connection and then never answers must not
    /// leave the caller pending, which would freeze both the React poll loop
    /// and the tray monitor on the last healthy snapshot.
    #[tokio::test]
    async fn a_wedged_daemon_fails_with_an_explicit_timeout() {
        tokio::time::pause();
        let sent = AtomicBool::new(false);
        let result = bounded_exchange(std::future::pending(), &sent).await;
        let message = result.err().map_or_default(|failure| failure.message);
        assert_eq!(message, "daemon did not respond within 3 seconds");
    }

    #[tokio::test]
    async fn a_timeout_before_the_request_was_written_is_not_an_unknown_outcome() {
        tokio::time::pause();
        let sent = AtomicBool::new(false);
        let failure = bounded_exchange(std::future::pending(), &sent).await.err();
        assert_eq!(
            failure.map(|failure| failure.kind),
            Some(FailureKind::Unreachable)
        );
    }

    #[tokio::test]
    async fn a_timeout_after_the_request_was_written_is_an_unknown_outcome() {
        tokio::time::pause();
        let sent = AtomicBool::new(false);
        let written = async {
            sent.store(true, Ordering::SeqCst);
            std::future::pending().await
        };
        let failure = bounded_exchange(written, &sent).await.err();
        assert_eq!(
            failure.map(|failure| failure.kind),
            Some(FailureKind::NoAnswer)
        );
    }

    #[test]
    fn the_ipc_timeout_stays_below_two_dashboard_poll_intervals() {
        assert!(DAEMON_REQUEST_TIMEOUT < std::time::Duration::from_secs(4));
    }

    #[tokio::test]
    async fn a_responsive_daemon_is_not_cut_short() {
        let sent = AtomicBool::new(false);
        let response = bounded_exchange(async { Ok(serde_json::json!({ "ok": true })) }, &sent)
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(response, serde_json::json!({ "ok": true }));
    }

    #[test]
    fn a_refusal_keeps_its_message_for_monitoring_callers() {
        let refused = serde_json::json!({ "ok": false, "error": "no such rule" });
        assert_eq!(refused_as_error(refused), Err(String::from("no such rule")));
        let silent = serde_json::json!({ "ok": false });
        assert_eq!(
            refused_as_error(silent),
            Err(String::from("daemon request failed"))
        );
        let accepted = serde_json::json!({ "ok": true, "data": 1 });
        assert_eq!(refused_as_error(accepted.clone()), Ok(accepted));
    }
}
