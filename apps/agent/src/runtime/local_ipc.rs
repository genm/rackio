//! Authorized OS-local IPC transport, command dispatch, and CLI client.

#[cfg(unix)]
use std::{fs, time::Instant};
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

#[cfg(windows)]
use anyhow::Context as _;
use anyhow::anyhow;
use rackio_core::{HealthSnapshot, HistoryResolution, NodeInfo};
use rackio_iroh::NodeRuntime;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::watch;

use crate::remote::{RemoteFleet, RemoteHistoryResolution, RemoteMachineSnapshot};

use super::config::{
    AgentConfig, AppPaths, ConfigUpdateError, add_advertise_address, config_revision, load_config,
    parse_advertise_address, remove_advertise_address, update_config, validate_bind_port,
    validate_relay_ca_certificate, validate_relay_url,
};

// The Windows local IPC listener has its own connect loop, so these bound the
// Unix accept loop only.
#[cfg(unix)]
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
#[cfg(unix)]
const ACCEPT_FAILURE_GRACE: Duration = Duration::from_secs(30);
const LOCAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest `LocalCommand` is a pairing import, whose bundle the desktop
/// already caps at 16 KiB. 64 KiB leaves ample headroom for every command while
/// keeping a single request bounded.
const MAX_LOCAL_REQUEST_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum LocalCommand {
    Status,
    FleetSnapshot,
    PairingCreate,
    PairingImport {
        bundle: String,
    },
    /// Stop watching a paired machine and delete its record from this viewer.
    /// The machine's own agent keeps its history and its peer list; only this
    /// side of the pairing is removed.
    MachineRemove {
        endpoint_id: String,
    },
    QueryHistory {
        endpoint_id: String,
        from_ms: i64,
        to_ms: i64,
        resolution: RemoteHistoryResolution,
    },
    PeerList,
    PeerRevoke {
        endpoint_id: String,
    },
    RelaySet {
        /// The configuration revision the caller edited from; see
        /// [`LocalCommand::SettingsGet`]. Absent applies to whatever is stored.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<String>,
        relay_url: Option<String>,
        /// The PEM file whose certificate authority signs the relay's TLS
        /// certificate, for a relay a public CA would never issue for. Absent
        /// keeps the public root set, which is the default.
        ///
        /// This is set with the relay and cleared with it: it is part of the
        /// same decision, not an independent one.
        ca_certificate: Option<PathBuf>,
    },
    BindPortSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<String>,
        bind_port: Option<u16>,
    },
    /// Inspect and change this machine's local health thresholds.
    Alerts {
        #[serde(flatten)]
        alert: AlertCommand,
        /// Refuse the change when the stored configuration is no longer the
        /// revision the caller read. Absent applies to whatever is stored.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<String>,
    },
    AdvertiseAddressAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<String>,
        address: String,
    },
    AdvertiseAddressRemove {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<String>,
        address: String,
    },
    AdvertiseAddressList,
    /// Read the network settings the daemon stores next to the values its
    /// running endpoint was bound with, and the revision to edit from.
    ///
    /// The two are reported separately because they differ after a change that
    /// needs a restart: showing the stored value as if it were running would
    /// claim an applied change the daemon has not made.
    SettingsGet,
    Doctor,
}

/// The threshold operations, mirroring `rackio alerts` so one shape describes
/// the CLI, the IPC contract and the daemon handler.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "alerts", rename_all = "snake_case")]
pub enum AlertCommand {
    /// Every effective rule, including the ones switched off.
    List,
    /// Change one rule. Absent fields keep whatever the rule has now, so
    /// retuning a level never restates the rest of the rule.
    Set {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metric: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comparison: Option<rackio_core::Comparison>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threshold: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        consecutive_samples: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        severity: Option<rackio_core::NodeState>,
    },
    /// Switch one rule on or off without losing its level.
    RuleEnabled { id: String, enabled: bool },
    /// Drop the operator's changes to one rule, or to all of them, restoring
    /// the shipped levels.
    Reset {
        /// `None` resets every rule on this machine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Switch local threshold evaluation on or off for this machine.
    Enabled { enabled: bool },
}

/// One effective rule as an operator surface reports it.
#[derive(Debug, Serialize)]
struct AlertRuleView {
    id: String,
    metric: String,
    comparison: rackio_core::Comparison,
    threshold: f64,
    consecutive_samples: u32,
    severity: rackio_core::NodeState,
    enabled: bool,
    source: rackio_core::AlertRuleSource,
    /// Whether Rackio ships a rule with this id. A configured rule that is not
    /// shipped is the operator's own, so resetting it removes it instead of
    /// restoring a shipped level.
    shipped: bool,
}

impl AlertRuleView {
    fn new(resolved: rackio_core::ResolvedAlertRule, shipped_ids: &[String]) -> Self {
        let shipped = shipped_ids.contains(&resolved.rule.id);
        Self {
            shipped,
            ..Self::from(resolved)
        }
    }
}

impl From<rackio_core::ResolvedAlertRule> for AlertRuleView {
    fn from(resolved: rackio_core::ResolvedAlertRule) -> Self {
        Self {
            shipped: false,
            id: resolved.rule.id,
            metric: resolved.rule.metric,
            comparison: resolved.rule.comparison,
            threshold: resolved.rule.threshold,
            consecutive_samples: resolved.rule.consecutive_samples,
            severity: resolved.rule.severity,
            enabled: resolved.enabled,
            source: resolved.source,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalResponse {
    pub ok: bool,
    pub data: Option<serde_json::Value>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// A stable machine-readable reason for a failure a client must tell apart
    /// from an ordinary refusal: `conflict` (stale `expected_revision`) or
    /// `saved_not_applied` (stored, but the running daemon did not take it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl LocalResponse {
    fn success<T: Serialize>(data: T) -> Self {
        match serde_json::to_value(data) {
            Ok(data) => Self {
                ok: true,
                data: Some(data),
                error: None,
                warnings: Vec::new(),
                code: None,
            },
            Err(error) => Self::failure(error),
        }
    }

    fn success_with_warning<T: Serialize>(data: T, warning: impl std::fmt::Display) -> Self {
        match serde_json::to_value(data) {
            Ok(data) => Self {
                ok: true,
                data: Some(data),
                error: None,
                warnings: vec![warning.to_string()],
                code: None,
            },
            Err(error) => Self::failure(error),
        }
    }

    fn failure(error: impl std::fmt::Display) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(error.to_string()),
            warnings: Vec::new(),
            code: None,
        }
    }

    fn coded_failure(code: &str, error: impl std::fmt::Display, data: serde_json::Value) -> Self {
        Self {
            ok: false,
            data: Some(data),
            error: Some(error.to_string()),
            warnings: Vec::new(),
            code: Some(code.to_owned()),
        }
    }

    /// Map a refused configuration update onto the wire. A stale revision is a
    /// conflict the client resolves by re-reading, not a generic failure.
    fn config_failure(error: ConfigUpdateError) -> Self {
        match error {
            ConfigUpdateError::Conflict { current } => Self::coded_failure(
                "conflict",
                "the configuration changed since it was read; reload it and retry",
                serde_json::json!({ "current_revision": current }),
            ),
            ConfigUpdateError::Rejected(reason) => Self::failure(reason),
            ConfigUpdateError::Storage(error) => Self::failure(error),
        }
    }
}

#[derive(Debug, Serialize)]
struct StatusPayload {
    node: NodeInfo,
    endpoint_id: String,
    direct_addresses: Vec<String>,
    relay_url: Option<String>,
    /// The configured fixed listen port, or `None` when this machine takes an
    /// ephemeral port that a restart will change.
    bind_port: Option<u16>,
    latest: Option<rackio_core::MetricSample>,
    health: HealthSnapshot,
    /// The local machine's live trend, in the same shape a remote snapshot
    /// carries, so viewers render every machine from one contract.
    trend: rackio_core::TrendWindow,
}

#[derive(Debug, Serialize)]
struct FleetPayload {
    local: StatusPayload,
    remotes: Vec<RemoteMachineSnapshot>,
}

/// The network values the running endpoint was bound with.
///
/// The endpoint reads these once, when it binds, so they stay what they were
/// until the daemon restarts however often the stored configuration changes.
/// Comparing them with the stored values is what tells an operator whether a
/// change is already in effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct EffectiveNetwork {
    relay_url: Option<String>,
    relay_ca_certificate: Option<PathBuf>,
    bind_port: Option<u16>,
    advertise_addresses: Vec<SocketAddr>,
}

impl EffectiveNetwork {
    pub(super) fn from_config(config: &AgentConfig) -> Self {
        Self {
            relay_url: config.relay_url.clone(),
            relay_ca_certificate: config.relay_ca_certificate.clone(),
            bind_port: config.bind_port,
            advertise_addresses: config.advertise_addresses.clone(),
        }
    }

    /// The fields whose stored value differs from the bound one.
    fn pending_restart(&self, saved: &Self) -> Vec<&'static str> {
        let mut pending = Vec::new();
        if self.relay_url != saved.relay_url {
            pending.push("relay_url");
        }
        if self.relay_ca_certificate != saved.relay_ca_certificate {
            pending.push("relay_ca_certificate");
        }
        if self.bind_port != saved.bind_port {
            pending.push("bind_port");
        }
        if self.advertise_addresses != saved.advertise_addresses {
            pending.push("advertise_addresses");
        }
        pending
    }
}

/// The settings read model: stored values, running values, and what a restart
/// would change. Carries no secret and no metric payload.
fn network_payload(
    config: &AgentConfig,
    revision: &str,
    effective: &EffectiveNetwork,
) -> serde_json::Value {
    let saved = EffectiveNetwork::from_config(config);
    let pending = effective.pending_restart(&saved);
    serde_json::json!({
        "saved": true,
        "revision": revision,
        "restart_required": !pending.is_empty(),
        "relay_url": config.relay_url,
        "relay_ca_certificate": config.relay_ca_certificate,
        "bind_port": config.bind_port,
        "advertise_addresses": config.advertise_addresses,
        "network": {
            "saved": saved,
            "effective": effective,
            "pending_restart": pending,
        },
    })
}

fn settings_get(paths: &AppPaths, effective: &EffectiveNetwork) -> LocalResponse {
    // Read the revision first: a write landing between the two reads then
    // makes the caller's next save conflict instead of overwriting silently.
    let revision = match config_revision(paths) {
        Ok(revision) => revision,
        Err(error) => return LocalResponse::failure(error),
    };
    match load_config(paths) {
        Ok(config) => LocalResponse::success(network_payload(&config, &revision, effective)),
        Err(error) => LocalResponse::failure(error),
    }
}

/// Apply one network change as a serialized, revision-checked update.
fn network_change(
    paths: &AppPaths,
    effective: &EffectiveNetwork,
    expected_revision: Option<&str>,
    change: impl FnOnce(&mut AgentConfig) -> Result<(), String>,
) -> LocalResponse {
    match update_config(paths, expected_revision, change) {
        Ok((config, revision)) => {
            LocalResponse::success(network_payload(&config, &revision, effective))
        }
        Err(error) => LocalResponse::config_failure(error),
    }
}

/// Everything a local command may act on.
///
/// Bundled rather than threaded through each platform listener: three listener
/// variants and two stream helpers all carry the same handles, so every new
/// daemon-side capability would otherwise mean five identical signature edits.
pub(super) struct LocalContext {
    paths: AppPaths,
    endpoint: iroh::Endpoint,
    runtime: Arc<NodeRuntime>,
    remote_fleet: RemoteFleet,
    /// The live rule set the sampler evaluates. Publishing here is what makes a
    /// threshold change take effect without restarting the daemon.
    alert_rules: watch::Sender<Vec<rackio_core::AlertRule>>,
    /// What the endpoint was bound with; see [`EffectiveNetwork`].
    effective_network: EffectiveNetwork,
}

impl LocalContext {
    pub(super) fn new(
        paths: AppPaths,
        endpoint: iroh::Endpoint,
        runtime: Arc<NodeRuntime>,
        remote_fleet: RemoteFleet,
        alert_rules: watch::Sender<Vec<rackio_core::AlertRule>>,
        effective_network: EffectiveNetwork,
    ) -> Arc<Self> {
        Arc::new(Self {
            paths,
            endpoint,
            runtime,
            remote_fleet,
            alert_rules,
            effective_network,
        })
    }
}

#[cfg(unix)]
pub(super) async fn run_local_server(context: Arc<LocalContext>) -> anyhow::Result<()> {
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
    use tokio::net::UnixListener;

    let socket = &context.paths.local_socket;
    match fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(socket)?,
        Ok(_) => anyhow::bail!("refusing to replace non-socket path {}", socket.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(socket)?;
    let shared = std::env::var_os("RACKIO_SHARED_SOCKET").is_some();
    fs::set_permissions(
        socket,
        fs::Permissions::from_mode(if shared { 0o660 } else { 0o600 }),
    )?;
    // A per-connection accept failure (an aborted client, a momentary fd
    // shortage) must not stop metric collection and remote monitoring. A
    // listener that never recovers still has to fail closed, so failures are
    // only tolerated while some accept succeeds within the grace window.
    let mut failing_since: Option<Instant> = None;
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => {
                failing_since = None;
                stream
            }
            Err(error) => {
                let since = *failing_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= ACCEPT_FAILURE_GRACE {
                    return Err(anyhow::Error::from(error).context(format!(
                        "local IPC listener failed continuously for {} seconds",
                        ACCEPT_FAILURE_GRACE.as_secs()
                    )));
                }
                tracing::warn!(error = %error, "local IPC accept failed; retrying");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                continue;
            }
        };
        if let Err(error) = stream.peer_cred() {
            tracing::warn!(error = %error, "local IPC caller credentials unavailable");
            continue;
        }
        tokio::spawn(serve_local_stream(stream, Arc::clone(&context)));
    }
}

#[cfg(windows)]
pub(super) async fn run_local_server(context: Arc<LocalContext>) -> anyhow::Result<()> {
    use rackio_windows_ipc::{PipeSecurity, VIEWER_GROUP_NAME, configured_pipe_name};
    use tokio::net::windows::named_pipe::ServerOptions;

    let security = PipeSecurity::for_local_group(VIEWER_GROUP_NAME)
        .context("Rackio viewer-group pipe ACL initialization failed")?;
    let pipe_name = configured_pipe_name()?;
    let mut first_options = ServerOptions::new();
    first_options
        .first_pipe_instance(true)
        .reject_remote_clients(true);
    let mut server = security.create_server(&first_options, &pipe_name)?;
    loop {
        server.connect().await?;
        let mut next_options = ServerOptions::new();
        next_options.reject_remote_clients(true);
        let next = security.create_server(&next_options, &pipe_name)?;
        let mut first_byte = [0_u8; 1];
        match tokio::time::timeout(Duration::from_secs(2), server.read_exact(&mut first_byte)).await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "local named-pipe caller closed before authorization");
                server = next;
                continue;
            }
            Err(error) => {
                tracing::warn!(error = %error, "local named-pipe caller timed out before authorization");
                server = next;
                continue;
            }
        }
        if let Err(error) = security.verify_client_after_read(&server) {
            tracing::warn!(error = %error, "rejected unauthorized local named-pipe caller");
            server = next;
            continue;
        }
        tokio::spawn(serve_local_stream_prefixed(
            server,
            first_byte.to_vec(),
            Arc::clone(&context),
        ));
        server = next;
    }
}

#[cfg(not(any(unix, windows)))]
pub(super) async fn run_local_server(_context: Arc<LocalContext>) -> anyhow::Result<()> {
    anyhow::bail!("local IPC is unsupported on this platform")
}

/// Read one bounded, timely `LocalCommand`, or the failure to report instead.
///
/// `reader` must already be limited to [`MAX_LOCAL_REQUEST_BYTES`]; hitting
/// that limit shows up here as a line with no terminating newline, which is
/// rejected rather than parsed as a truncated command.
async fn read_local_request<R>(reader: &mut R) -> Result<LocalCommand, LocalResponse>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut line = String::new();
    match tokio::time::timeout(
        LOCAL_REQUEST_TIMEOUT,
        tokio::io::AsyncBufReadExt::read_line(reader, &mut line),
    )
    .await
    {
        Err(_) => Err(LocalResponse::failure(
            "local request timed out before a complete command",
        )),
        Ok(Err(error)) => Err(LocalResponse::failure(error)),
        Ok(Ok(0)) => Err(LocalResponse::failure("empty local request")),
        Ok(Ok(_)) if !line.ends_with('\n') => Err(LocalResponse::failure(format!(
            "local request exceeded {MAX_LOCAL_REQUEST_BYTES} bytes without a newline"
        ))),
        Ok(Ok(_)) => {
            serde_json::from_str::<LocalCommand>(line.trim_end()).map_err(LocalResponse::failure)
        }
    }
}

// Only the Unix listener hands a bare stream over; the Windows listener has
// already consumed its first byte and uses the prefixed form.
#[cfg(unix)]
async fn serve_local_stream<S>(stream: S, context: Arc<LocalContext>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_local_stream_prefixed(stream, Vec::new(), context).await;
}

async fn serve_local_stream_prefixed<S>(stream: S, prefix: Vec<u8>, context: Arc<LocalContext>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (read, mut write) = tokio::io::split(stream);
    // Bound the request itself. On the shared socket every viewer-group member
    // can connect, and an unbounded `next_line` lets one of them park a task
    // forever or stream a line until the daemon runs out of memory — stopping
    // metric collection for everyone.
    let mut reader = BufReader::new(
        std::io::Cursor::new(prefix)
            .chain(read)
            .take(MAX_LOCAL_REQUEST_BYTES),
    );
    let response = match read_local_request(&mut reader).await {
        Ok(command) => handle_local(&context, command).await,
        Err(response) => response,
    };
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let _ = write.write_all(&bytes).await;
    }
}

async fn handle_local(context: &LocalContext, command: LocalCommand) -> LocalResponse {
    let LocalContext {
        paths,
        endpoint,
        runtime,
        remote_fleet,
        alert_rules,
        effective_network,
    } = context;
    match command {
        LocalCommand::Status | LocalCommand::Doctor => {
            match local_status(paths, endpoint, runtime).await {
                Ok(local) => LocalResponse::success(local),
                Err(error) => LocalResponse::failure(error),
            }
        }
        LocalCommand::FleetSnapshot => match local_status(paths, endpoint, runtime).await {
            Ok(local) => LocalResponse::success(FleetPayload {
                local,
                remotes: remote_fleet.snapshots().await,
            }),
            Err(error) => LocalResponse::failure(error),
        },
        LocalCommand::PairingCreate => create_pairing_bundle(paths, endpoint, runtime).await,
        LocalCommand::PairingImport { bundle } => {
            match remote_fleet.import_pairing(&bundle).await {
                Ok(machine) => LocalResponse::success(machine),
                Err(error) => LocalResponse::failure(error),
            }
        }
        LocalCommand::MachineRemove { endpoint_id } => {
            match remote_fleet.remove_machine(&endpoint_id).await {
                Ok(removed) => LocalResponse::success(serde_json::json!({ "removed": removed })),
                Err(error) => LocalResponse::failure(error),
            }
        }
        LocalCommand::QueryHistory {
            endpoint_id,
            from_ms,
            to_ms,
            resolution,
        } => {
            if endpoint_id == endpoint.id().to_string() {
                handle_local_history(runtime, from_ms, to_ms, resolution).await
            } else {
                handle_remote_history(remote_fleet, &endpoint_id, from_ms, to_ms, resolution).await
            }
        }
        LocalCommand::PeerList => match runtime.peers.list() {
            Ok(peers) => LocalResponse::success(peers),
            Err(error) => LocalResponse::failure(error),
        },
        LocalCommand::PeerRevoke { endpoint_id } => match runtime.revoke_peer(&endpoint_id) {
            Ok(removed) => LocalResponse::success(serde_json::json!({ "revoked": removed })),
            Err(error) => LocalResponse::failure(error),
        },
        LocalCommand::Alerts {
            alert,
            expected_revision,
        } => handle_alerts(paths, alert_rules, expected_revision.as_deref(), alert),
        command @ (LocalCommand::BindPortSet { .. }
        | LocalCommand::AdvertiseAddressAdd { .. }
        | LocalCommand::AdvertiseAddressRemove { .. }
        | LocalCommand::RelaySet { .. }) => {
            handle_network_change(paths, effective_network, command)
        }
        LocalCommand::AdvertiseAddressList => match load_config(paths) {
            Ok(config) => LocalResponse::success(serde_json::json!({
                "advertise_addresses": config.advertise_addresses
            })),
            Err(error) => LocalResponse::failure(error),
        },
        LocalCommand::SettingsGet => settings_get(paths, effective_network),
    }
}

/// The commands that change a network setting, each as one serialized,
/// revision-checked update that reports the stored and the running values.
fn handle_network_change(
    paths: &AppPaths,
    effective: &EffectiveNetwork,
    command: LocalCommand,
) -> LocalResponse {
    match command {
        LocalCommand::BindPortSet {
            expected_revision,
            bind_port,
        } => set_bind_port(paths, effective, expected_revision.as_deref(), bind_port),
        LocalCommand::AdvertiseAddressAdd {
            expected_revision,
            address,
        } => update_advertise_addresses(
            paths,
            effective,
            expected_revision.as_deref(),
            &address,
            add_advertise_address,
        ),
        LocalCommand::AdvertiseAddressRemove {
            expected_revision,
            address,
        } => update_advertise_addresses(
            paths,
            effective,
            expected_revision.as_deref(),
            &address,
            remove_advertise_address,
        ),
        LocalCommand::RelaySet {
            expected_revision,
            relay_url,
            ca_certificate,
        } => set_relay(
            paths,
            effective,
            expected_revision.as_deref(),
            relay_url,
            ca_certificate,
        ),
        // Routed here only for the four commands above; refuse anything else
        // rather than guess.
        _ => LocalResponse::failure("not a network settings change"),
    }
}

/// Change the fixed listen port. Only this field changes: `update_config`
/// carries every other stored value over, so one setting never discards the
/// rest. The endpoint binds once, so a change is pending until a restart.
fn set_bind_port(
    paths: &AppPaths,
    effective: &EffectiveNetwork,
    expected_revision: Option<&str>,
    bind_port: Option<u16>,
) -> LocalResponse {
    if let Err(error) = validate_bind_port(bind_port) {
        return LocalResponse::failure(error);
    }
    network_change(paths, effective, expected_revision, |config| {
        config.bind_port = bind_port;
        Ok(())
    })
}

/// Apply one operator change to the relay and its trust anchor, and persist it.
///
/// The URL and the CA are one decision, so they are validated together and
/// written together: clearing or replacing the relay clears or replaces the
/// anchor with it, and a stale CA is never left trusting an authority for a
/// relay nobody chose.
///
/// Everything is checked before anything is loaded or written. A CA that cannot
/// anchor the relay would otherwise be stored as accepted and only surface at
/// the next daemon start — by which time the working relay the operator already
/// had would be gone.
///
/// Nothing is contacted. The URL is parsed and the CA file read from this
/// machine's own filesystem; no name is resolved and no relay is dialled.
///
/// A restart is reported as required because the endpoint reads both values
/// when it binds.
fn set_relay(
    paths: &AppPaths,
    effective: &EffectiveNetwork,
    expected_revision: Option<&str>,
    relay_url: Option<String>,
    ca_certificate: Option<PathBuf>,
) -> LocalResponse {
    if let Err(error) = validate_relay_url(relay_url.as_deref()) {
        return LocalResponse::failure(error);
    }
    if let Err(error) =
        validate_relay_ca_certificate(relay_url.as_deref(), ca_certificate.as_deref())
    {
        return LocalResponse::failure(error);
    }
    // Only the relay and its anchor change: `update_config` carries every other
    // stored value over, so a relay change never discards the operator's alert
    // thresholds.
    network_change(paths, effective, expected_revision, |config| {
        config.relay_url = relay_url;
        config.relay_ca_certificate = ca_certificate;
        Ok(())
    })
}

/// The operator's entry for `id`, created empty if this is their first change
/// to it. An override carrying only an id is a no-op, so an unused entry
/// changes nothing.
fn alert_entry<'a>(
    config: &'a mut super::config::AgentConfig,
    id: &str,
) -> &'a mut rackio_core::AlertRuleConfig {
    if let Some(index) = config.alerts.iter().position(|entry| entry.id == id) {
        return &mut config.alerts[index];
    }
    config.alerts.push(rackio_core::AlertRuleConfig::new(id));
    config
        .alerts
        .last_mut()
        .unwrap_or_else(|| unreachable!("the entry was just pushed"))
}

fn alert_listing(config: &AgentConfig, revision: &str) -> LocalResponse {
    match config.resolved_alert_rules() {
        Ok(rules) => {
            let shipped_ids: Vec<String> = rackio_core::default_alert_rules()
                .into_iter()
                .map(|rule| rule.id)
                .collect();
            LocalResponse::success(serde_json::json!({
            "revision": revision,
            "alerts_enabled": config.alerts_enabled,
            "sample_interval_seconds": super::sampling::SAMPLE_INTERVAL.as_secs(),
            "rules": rules
                .into_iter()
                .map(|rule| AlertRuleView::new(rule, &shipped_ids))
                .collect::<Vec<_>>(),
            }))
        }
        Err(error) => LocalResponse::failure(error),
    }
}

/// Apply a threshold change: validate, persist, then publish to the running
/// sampler.
///
/// Validation happens before the file is written, so a rejected change leaves
/// both the configuration and the running rules exactly as they were — a
/// daemon that refused to start on its own saved configuration would be a
/// machine an operator silenced by accident.
fn update_alerts(
    paths: &AppPaths,
    alert_rules: &watch::Sender<Vec<rackio_core::AlertRule>>,
    expected_revision: Option<&str>,
    change: impl FnOnce(&mut AgentConfig),
) -> LocalResponse {
    // Validation runs inside the update, before anything is written.
    let (config, revision) = match update_config(paths, expected_revision, |config| {
        change(config);
        config.alert_rules().map(|_| ())
    }) {
        Ok(saved) => saved,
        Err(error) => return LocalResponse::config_failure(error),
    };
    let effective = match config.alert_rules() {
        Ok(rules) => rules,
        Err(error) => return LocalResponse::failure(error),
    };
    if alert_rules.send(effective).is_err() {
        // The sampler is gone, so the saved rules are not the running ones.
        // Reporting success here would tell an operator their machine is
        // watching a threshold that nothing is evaluating; reporting a plain
        // failure would hide that the change is stored.
        return LocalResponse::coded_failure(
            "saved_not_applied",
            "thresholds were saved but the sampler is not running; restart the daemon",
            serde_json::json!({ "revision": revision }),
        );
    }
    tracing::info!(
        rules = alert_rules.borrow().len(),
        alerts_enabled = config.alerts_enabled,
        "local health thresholds changed"
    );
    alert_listing(&config, &revision)
}

fn handle_alerts(
    paths: &AppPaths,
    alert_rules: &watch::Sender<Vec<rackio_core::AlertRule>>,
    expected_revision: Option<&str>,
    command: AlertCommand,
) -> LocalResponse {
    match command {
        AlertCommand::List => {
            let revision = match config_revision(paths) {
                Ok(revision) => revision,
                Err(error) => return LocalResponse::failure(error),
            };
            match load_config(paths) {
                Ok(config) => alert_listing(&config, &revision),
                Err(error) => LocalResponse::failure(error),
            }
        }
        AlertCommand::Set {
            id,
            metric,
            comparison,
            threshold,
            consecutive_samples,
            severity,
        } => update_alerts(paths, alert_rules, expected_revision, |config| {
            let entry = alert_entry(config, &id);
            // Absent means "leave as is": an operator raising a threshold must
            // not silently reset the sample window along with it.
            if metric.is_some() {
                entry.metric = metric;
            }
            if comparison.is_some() {
                entry.comparison = comparison;
            }
            if threshold.is_some() {
                entry.threshold = threshold;
            }
            if consecutive_samples.is_some() {
                entry.consecutive_samples = consecutive_samples;
            }
            if severity.is_some() {
                entry.severity = severity;
            }
        }),
        AlertCommand::RuleEnabled { id, enabled } => {
            update_alerts(paths, alert_rules, expected_revision, |config| {
                alert_entry(config, &id).enabled = Some(enabled);
            })
        }
        AlertCommand::Reset { id } => {
            update_alerts(paths, alert_rules, expected_revision, |config| match id {
                Some(id) => config.alerts.retain(|entry| entry.id != id),
                None => config.alerts.clear(),
            })
        }
        AlertCommand::Enabled { enabled } => {
            update_alerts(paths, alert_rules, expected_revision, |config| {
                config.alerts_enabled = enabled;
            })
        }
    }
}

/// Apply one operator change to the advertised addresses and persist it.
///
/// The address is parsed and the change applied entirely locally: nothing is
/// resolved, probed or connected to. An address that turns out to be wrong is
/// an ordinary unreachable candidate and surfaces as the existing
/// unreachable-machine state, never as a silent correction.
///
/// A restart is reported as required because the endpoint reads these
/// addresses when it binds: until then the change reaches new pairing bundles
/// but not `status.direct_addresses` and not path selection.
fn update_advertise_addresses(
    paths: &AppPaths,
    effective: &EffectiveNetwork,
    expected_revision: Option<&str>,
    address: &str,
    update: fn(&mut Vec<SocketAddr>, SocketAddr) -> Result<(), String>,
) -> LocalResponse {
    let address = match parse_advertise_address(address) {
        Ok(address) => address,
        Err(error) => return LocalResponse::failure(error),
    };
    network_change(paths, effective, expected_revision, |config| {
        update(&mut config.advertise_addresses, address)
    })
}

/// The direct candidates a pairing bundle carries: the addresses this machine
/// observes on its own interfaces, then the operator-configured ones it cannot
/// observe, such as a router's forwarded address.
///
/// Order is stable and duplicates are dropped, so a machine whose forwarded
/// address happens to match an interface address is offered once.
fn bundle_direct_addresses(observed: &[SocketAddr], advertised: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut addresses: Vec<SocketAddr> = Vec::with_capacity(observed.len() + advertised.len());
    for address in observed.iter().chain(advertised.iter()) {
        if !addresses.contains(address) {
            addresses.push(*address);
        }
    }
    addresses
}

async fn local_status(
    paths: &AppPaths,
    endpoint: &iroh::Endpoint,
    runtime: &Arc<NodeRuntime>,
) -> anyhow::Result<StatusPayload> {
    let config = load_config(paths)?;
    // Read the watch channel into an owned value before the first await: its
    // guard is not `Send`, and holding it across one makes this whole task
    // unspawnable.
    let latest = runtime.latest.borrow().clone();
    Ok(StatusPayload {
        node: runtime.info.clone(),
        endpoint_id: endpoint.id().to_string(),
        direct_addresses: endpoint
            .addr()
            .ip_addrs()
            .map(std::string::ToString::to_string)
            .collect(),
        relay_url: config.relay_url,
        bind_port: config.bind_port,
        latest,
        health: runtime.health.read().await.clone(),
        trend: runtime.trend.read().await.clone(),
    })
}

async fn create_pairing_bundle(
    paths: &AppPaths,
    endpoint: &iroh::Endpoint,
    runtime: &Arc<NodeRuntime>,
) -> LocalResponse {
    let config = match load_config(paths) {
        Ok(config) => config,
        Err(error) => return LocalResponse::failure(error),
    };
    // A bundle publishes the file's relay and advertised addresses to another
    // machine, so refuse to mint one while the file holds values no command
    // would store — a hand edit made while the daemon ran would otherwise
    // cross the wire unchecked.
    if let Err(error) = config.validate() {
        return LocalResponse::failure(format!(
            "{} is not a usable configuration: {error}",
            super::config_path(paths).display()
        ));
    }
    let observed: Vec<SocketAddr> = endpoint.addr().ip_addrs().copied().collect();
    let addresses = bundle_direct_addresses(&observed, &config.advertise_addresses);
    let relay_urls = config.relay_url.into_iter().collect();
    let encoded = match runtime.pairing.lock() {
        Ok(mut pairing) => {
            let bundle = pairing.open(runtime.info.node_id, endpoint.id(), addresses, relay_urls);
            match bundle.encode() {
                Ok(encoded) => encoded,
                Err(error) => return LocalResponse::failure(error),
            }
        }
        Err(_) => return LocalResponse::failure("pairing state lock is unavailable"),
    };
    match runtime.pairing_mdns.open(endpoint).await {
        Ok(generation) => {
            let pairing_mdns = Arc::clone(&runtime.pairing_mdns);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_mins(5)).await;
                if pairing_mdns.close_if_generation(generation).await {
                    tracing::info!("pairing mDNS advertisement expired");
                }
            });
            LocalResponse::success(encoded)
        }
        Err(error) => {
            tracing::warn!(error = %error, "pairing window opened without LAN advertisement");
            LocalResponse::success_with_warning(encoded, error)
        }
    }
}

async fn handle_remote_history(
    remote_fleet: &RemoteFleet,
    endpoint_id: &str,
    from_ms: i64,
    to_ms: i64,
    resolution: RemoteHistoryResolution,
) -> LocalResponse {
    match remote_fleet
        .query_history(endpoint_id, from_ms, to_ms, resolution)
        .await
    {
        Ok(samples) => LocalResponse::success(samples),
        Err(error) => LocalResponse::failure(error),
    }
}

async fn handle_local_history(
    runtime: &Arc<NodeRuntime>,
    from_ms: i64,
    to_ms: i64,
    resolution: RemoteHistoryResolution,
) -> LocalResponse {
    const MAX_HISTORY_RANGE_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
    if from_ms > to_ms || to_ms.saturating_sub(from_ms) > MAX_HISTORY_RANGE_MS {
        return LocalResponse::failure("history range is invalid or exceeds seven days");
    }
    let resolution = match resolution {
        RemoteHistoryResolution::Raw => HistoryResolution::Raw,
        RemoteHistoryResolution::Minute => HistoryResolution::Minute,
    };
    match runtime.store.lock().await.query(from_ms, to_ms, resolution) {
        Ok(samples) => LocalResponse::success(samples),
        Err(error) => LocalResponse::failure(error),
    }
}

#[cfg(unix)]
pub async fn request_local(
    paths: &AppPaths,
    command: LocalCommand,
) -> anyhow::Result<LocalResponse> {
    use tokio::net::UnixStream;

    let candidates = local_socket_candidates(paths, std::env::var_os("RACKIO_SOCKET").is_some());
    let mut connected = None;
    let mut errors = Vec::new();
    for candidate in candidates {
        match UnixStream::connect(&candidate).await {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(error) => errors.push(format!("{}: {error}", candidate.display())),
        }
    }
    let stream = connected.ok_or_else(|| {
        anyhow!(
            "daemon is not reachable at any local socket ({})",
            errors.join("; ")
        )
    })?;
    let (read, mut write) = stream.into_split();
    let mut request = serde_json::to_vec(&command)?;
    request.push(b'\n');
    write.write_all(&request).await?;
    let mut lines = BufReader::new(read).lines();
    let line = lines
        .next_line()
        .await?
        .ok_or_else(|| anyhow!("daemon closed the local connection without a response"))?;
    Ok(serde_json::from_str(&line)?)
}

#[cfg(unix)]
fn local_socket_candidates(paths: &AppPaths, explicit: bool) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    let user_runtime_socket = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|runtime_dir| runtime_dir.join("rackio/agent.sock"));
    #[cfg(not(target_os = "linux"))]
    let user_runtime_socket = None;

    local_socket_candidates_with_runtime_socket(paths, explicit, user_runtime_socket)
}

#[cfg(unix)]
fn local_socket_candidates_with_runtime_socket(
    paths: &AppPaths,
    explicit: bool,
    user_runtime_socket: Option<PathBuf>,
) -> Vec<PathBuf> {
    if explicit {
        return vec![paths.local_socket.clone()];
    }
    let mut candidates = Vec::new();
    // Installed services use a machine-wide socket. A user-level systemd
    // service uses XDG_RUNTIME_DIR, while developer daemons retain their
    // per-user state socket as a fallback.
    #[cfg(target_os = "linux")]
    candidates.push(PathBuf::from("/run/rackio/agent.sock"));
    #[cfg(target_os = "macos")]
    candidates.push(PathBuf::from(
        "/Library/Application Support/Rackio/run/agent.sock",
    ));
    if let Some(user_runtime_socket) = user_runtime_socket.filter(|socket| socket.is_absolute())
        && !candidates.contains(&user_runtime_socket)
    {
        candidates.push(user_runtime_socket);
    }
    if !candidates.contains(&paths.local_socket) {
        candidates.push(paths.local_socket.clone());
    }
    candidates
}

#[cfg(windows)]
pub async fn request_local(
    _paths: &AppPaths,
    command: LocalCommand,
) -> anyhow::Result<LocalResponse> {
    let pipe_name = rackio_windows_ipc::configured_pipe_name()?;
    let stream = rackio_windows_ipc::connect_client(&pipe_name).await?;
    let (read, mut write) = tokio::io::split(stream);
    let mut request = serde_json::to_vec(&command)?;
    request.push(b'\n');
    write.write_all(&request).await?;
    let mut lines = BufReader::new(read).lines();
    let line = lines
        .next_line()
        .await?
        .ok_or_else(|| anyhow!("daemon closed the local connection without a response"))?;
    Ok(serde_json::from_str(&line)?)
}

#[cfg(not(any(unix, windows)))]
pub async fn request_local(
    _paths: &AppPaths,
    _command: LocalCommand,
) -> anyhow::Result<LocalResponse> {
    anyhow::bail!("local IPC is unsupported on this platform")
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::path::PathBuf;

    use std::net::SocketAddr;

    use super::{MAX_LOCAL_REQUEST_BYTES, bundle_direct_addresses, read_local_request};

    fn address(value: &str) -> SocketAddr {
        value.parse().unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn a_bundle_offers_interface_and_advertised_addresses_once_each() {
        let observed = [address("192.168.102.10:41641"), address("10.0.0.4:41641")];
        // The operator configured the router's forwarded address and, by
        // mistake, one address the machine already observes.
        let advertised = [
            address("198.51.100.7:41641"),
            address("192.168.102.10:41641"),
        ];

        let addresses = bundle_direct_addresses(&observed, &advertised);

        assert_eq!(
            addresses,
            vec![
                address("192.168.102.10:41641"),
                address("10.0.0.4:41641"),
                address("198.51.100.7:41641"),
            ]
        );
    }

    #[test]
    fn an_address_the_endpoint_already_publishes_is_still_offered_once() {
        // The configured addresses reach the endpoint as external addresses,
        // so the endpoint's own advertised set contains them too. The overlap
        // is now the normal case rather than an operator mistake, and the
        // bundle must not list the same candidate twice because of it.
        let observed = [
            address("192.168.102.10:41641"),
            address("198.51.100.7:41641"),
        ];
        let advertised = [address("198.51.100.7:41641")];

        assert_eq!(
            bundle_direct_addresses(&observed, &advertised),
            vec![
                address("192.168.102.10:41641"),
                address("198.51.100.7:41641"),
            ]
        );
    }

    #[test]
    fn a_bundle_without_advertised_addresses_is_unchanged() {
        let observed = [address("192.168.102.10:41641")];

        assert_eq!(
            bundle_direct_addresses(&observed, &[]),
            vec![address("192.168.102.10:41641")]
        );
    }

    async fn read_request(payload: &[u8]) -> Result<super::LocalCommand, super::LocalResponse> {
        let mut reader = tokio::io::BufReader::new(tokio::io::AsyncReadExt::take(
            payload,
            MAX_LOCAL_REQUEST_BYTES,
        ));
        read_local_request(&mut reader).await
    }

    fn context_paths(root: &std::path::Path) -> super::AppPaths {
        super::AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            state: root.join("state"),
            log: root.join("log"),
            #[cfg(unix)]
            local_socket: root.join("agent.sock"),
        }
    }

    fn rule_named<'a>(
        response: &'a super::LocalResponse,
        id: &str,
    ) -> &'a serde_json::Map<String, serde_json::Value> {
        response
            .data
            .as_ref()
            .and_then(|data| data.get("rules"))
            .and_then(serde_json::Value::as_array)
            .and_then(|rules| {
                rules.iter().find_map(|rule| {
                    let rule = rule.as_object()?;
                    (rule.get("id")?.as_str()? == id).then_some(rule)
                })
            })
            .unwrap_or_else(|| panic!("{id} is missing from {response:?}"))
    }

    #[test]
    fn a_threshold_change_is_saved_and_handed_to_the_running_sampler() {
        // Thresholds are changed while watching a machine misbehave. A change
        // that only lands in a file the sampler already read would leave the
        // operator watching a level nothing is evaluating.
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let (rules, _receiver) = super::watch::channel(Vec::new());

        let response = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Set {
                id: String::from("disk-capacity-warning"),
                metric: None,
                comparison: None,
                threshold: Some(80.0),
                consecutive_samples: None,
                severity: None,
            },
        );

        assert!(response.ok, "{response:?}");
        assert_eq!(
            rule_named(&response, "disk-capacity-warning").get("threshold"),
            Some(&serde_json::json!(80.0))
        );
        let running = rules.borrow();
        let applied = running
            .iter()
            .find(|rule| rule.id == "disk-capacity-warning")
            .unwrap_or_else(|| panic!("the sampler did not receive the rule"));
        assert!((applied.threshold - 80.0).abs() < f64::EPSILON);
        // Only the change is persisted, so later releases still reach the
        // levels this operator never touched.
        let saved = std::fs::read_to_string(paths.config.join("config.json"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(saved.contains("disk-capacity-warning"), "{saved}");
        assert!(!saved.contains("disk-capacity-critical"), "{saved}");
    }

    #[test]
    fn a_rejected_change_leaves_both_the_file_and_the_running_rules_alone() {
        // Saving first and validating later would let one bad command wedge the
        // daemon out of starting, silencing the machine.
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let (rules, _receiver) = super::watch::channel(Vec::new());

        let response = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Set {
                id: String::from("disk-capacity-warning"),
                metric: Some(String::from("gpu_percent")),
                comparison: None,
                threshold: None,
                consecutive_samples: None,
                severity: None,
            },
        );

        assert!(!response.ok);
        assert!(
            response
                .error
                .as_deref()
                .is_some_and(|error| error.contains("gpu_percent")),
            "{response:?}"
        );
        assert!(rules.borrow().is_empty(), "nothing may reach the sampler");
        assert!(!paths.config.join("config.json").exists());
    }

    #[test]
    fn switching_alerting_off_hands_the_sampler_an_empty_rule_set() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let (rules, _receiver) = super::watch::channel(rackio_core::default_alert_rules());

        let off = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Enabled { enabled: false },
        );

        assert!(off.ok, "{off:?}");
        assert!(rules.borrow().is_empty());
        // The rules stay listed, or an operator could not turn them back on.
        assert!(
            rule_named(&off, "disk-capacity-warning")
                .get("enabled")
                .is_some()
        );

        let on = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Enabled { enabled: true },
        );
        assert!(on.ok, "{on:?}");
        assert_eq!(
            rules.borrow().len(),
            rackio_core::default_alert_rules().len()
        );
    }

    #[test]
    fn a_change_that_cannot_reach_the_sampler_is_not_reported_as_applied() {
        // The sampler task is gone: the file now says something the machine is
        // not doing, and the operator has to hear that.
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let (rules, receiver) = super::watch::channel(Vec::new());
        drop(receiver);

        let response = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Enabled { enabled: false },
        );

        assert!(!response.ok);
        assert!(
            response
                .error
                .as_deref()
                .is_some_and(|error| error.contains("restart")),
            "{response:?}"
        );
        // A client must be able to tell "stored but not running" from a plain
        // refusal, and learn the revision that was stored.
        assert_eq!(response.code.as_deref(), Some("saved_not_applied"));
        assert!(
            response
                .data
                .as_ref()
                .and_then(|data| data.get("revision"))
                .is_some()
        );
    }

    fn effective_of(paths: &super::AppPaths) -> super::EffectiveNetwork {
        super::EffectiveNetwork::from_config(
            &super::load_config(paths).unwrap_or_else(|error| panic!("{error}")),
        )
    }

    fn revision_of(response: &super::LocalResponse) -> String {
        response
            .data
            .as_ref()
            .and_then(|data| data.get("revision"))
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| panic!("no revision in {response:?}"), str::to_owned)
    }

    fn bind_port(port: Option<u16>, expected_revision: Option<&str>) -> super::LocalCommand {
        super::LocalCommand::BindPortSet {
            expected_revision: expected_revision.map(str::to_owned),
            bind_port: port,
        }
    }

    #[test]
    fn the_listing_says_which_rules_ship_and_how_long_a_sample_is() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let (rules, _receiver) = super::watch::channel(Vec::new());
        let custom = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Set {
                id: String::from("my-cpu"),
                metric: Some(String::from("cpu_percent")),
                comparison: Some(rackio_core::Comparison::GreaterThanOrEqual),
                threshold: Some(70.0),
                consecutive_samples: Some(5),
                severity: Some(rackio_core::NodeState::Warning),
            },
        );
        assert!(custom.ok, "{custom:?}");
        let data = custom.data.as_ref().unwrap_or_else(|| panic!("{custom:?}"));
        assert_eq!(data["sample_interval_seconds"], serde_json::json!(2));
        assert_eq!(
            rule_named(&custom, "my-cpu").get("shipped"),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            rule_named(&custom, "disk-capacity-warning").get("shipped"),
            Some(&serde_json::json!(true))
        );
    }

    #[test]
    fn a_network_change_is_pending_until_the_running_endpoint_has_it() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let effective = effective_of(&paths);

        let changed = super::handle_network_change(&paths, &effective, bind_port(Some(4100), None));
        assert!(changed.ok, "{changed:?}");
        let data = changed
            .data
            .as_ref()
            .unwrap_or_else(|| panic!("{changed:?}"));
        assert_eq!(data["restart_required"], serde_json::json!(true));
        assert_eq!(
            data["network"]["pending_restart"],
            serde_json::json!(["bind_port"])
        );
        // The running endpoint is still bound the way it was.
        assert_eq!(
            data["network"]["effective"]["bind_port"],
            serde_json::Value::Null
        );
        assert_eq!(
            data["network"]["saved"]["bind_port"],
            serde_json::json!(4100)
        );

        // Putting the value back needs no restart: nothing differs any more.
        let reverted = super::handle_network_change(&paths, &effective, bind_port(None, None));
        let data = reverted
            .data
            .as_ref()
            .unwrap_or_else(|| panic!("{reverted:?}"));
        assert_eq!(data["restart_required"], serde_json::json!(false));
    }

    #[test]
    fn a_stale_form_cannot_overwrite_a_newer_change_to_the_same_field() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let effective = effective_of(&paths);
        let read = super::settings_get(&paths, &effective);
        assert!(read.ok, "{read:?}");
        let seen = revision_of(&read);

        // A CLI writer lands first.
        let cli = super::handle_network_change(&paths, &effective, bind_port(Some(4200), None));
        assert!(cli.ok, "{cli:?}");

        let stale =
            super::handle_network_change(&paths, &effective, bind_port(Some(4300), Some(&seen)));
        assert!(!stale.ok);
        assert_eq!(stale.code.as_deref(), Some("conflict"));
        assert_eq!(
            stale
                .data
                .as_ref()
                .and_then(|data| data.get("current_revision")),
            Some(&serde_json::json!(revision_of(&cli)))
        );
        let stored = super::load_config(&paths).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(stored.bind_port, Some(4200));

        // Re-reading and retrying from the current revision succeeds.
        let retried = super::handle_network_change(
            &paths,
            &effective,
            bind_port(Some(4300), Some(&revision_of(&cli))),
        );
        assert!(retried.ok, "{retried:?}");
    }

    #[test]
    fn a_stale_alert_edit_is_a_conflict_and_changes_neither_file_nor_sampler() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let effective = effective_of(&paths);
        let (rules, _receiver) = super::watch::channel(Vec::new());
        let seen = revision_of(&super::settings_get(&paths, &effective));
        let moved = super::handle_network_change(&paths, &effective, bind_port(Some(4400), None));
        assert!(moved.ok, "{moved:?}");

        let response = super::handle_alerts(
            &paths,
            &rules,
            Some(&seen),
            super::AlertCommand::Enabled { enabled: false },
        );

        assert_eq!(response.code.as_deref(), Some("conflict"), "{response:?}");
        assert!(rules.borrow().is_empty(), "nothing may reach the sampler");
        let stored = super::load_config(&paths).unwrap_or_else(|error| panic!("{error}"));
        assert!(stored.alerts_enabled);
        assert_eq!(stored.bind_port, Some(4400));
    }

    #[test]
    fn a_network_change_keeps_the_alert_thresholds_it_did_not_touch() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let effective = effective_of(&paths);
        let (rules, _receiver) = super::watch::channel(Vec::new());
        let tuned = super::handle_alerts(
            &paths,
            &rules,
            None,
            super::AlertCommand::Set {
                id: String::from("disk-capacity-warning"),
                metric: None,
                comparison: None,
                threshold: Some(81.0),
                consecutive_samples: None,
                severity: None,
            },
        );
        assert!(tuned.ok, "{tuned:?}");

        let changed = super::handle_network_change(&paths, &effective, bind_port(Some(4500), None));
        assert!(changed.ok, "{changed:?}");

        let saved = std::fs::read_to_string(paths.config.join("config.json"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(saved.contains("disk-capacity-warning"), "{saved}");
    }

    #[test]
    fn an_unreadable_configuration_is_an_error_not_default_settings() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let paths = context_paths(directory.path());
        let effective = effective_of(&paths);
        std::fs::create_dir_all(&paths.config).unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(paths.config.join("config.json"), "{ not json")
            .unwrap_or_else(|error| panic!("{error}"));

        let read = super::settings_get(&paths, &effective);

        assert!(!read.ok, "{read:?}");
        assert!(read.data.is_none());
    }

    #[test]
    fn commands_without_a_revision_still_parse_for_older_clients() {
        let command: super::LocalCommand =
            serde_json::from_str(r#"{"command":"bind_port_set","bind_port":4000}"#)
                .unwrap_or_else(|error| panic!("{error}"));
        assert!(matches!(
            command,
            super::LocalCommand::BindPortSet {
                expected_revision: None,
                bind_port: Some(4000)
            }
        ));
        let alerts: super::LocalCommand =
            serde_json::from_str(r#"{"command":"alerts","alerts":"enabled","enabled":false}"#)
                .unwrap_or_else(|error| panic!("{error}"));
        assert!(matches!(
            alerts,
            super::LocalCommand::Alerts {
                expected_revision: None,
                ..
            }
        ));
        let with_revision: super::LocalCommand = serde_json::from_str(
            r#"{"command":"alerts","alerts":"enabled","enabled":false,"expected_revision":"abc"}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert!(matches!(
            with_revision,
            super::LocalCommand::Alerts {
                expected_revision: Some(_),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn accepts_a_well_formed_local_command() {
        let command = read_request(b"{\"command\":\"status\"}\n")
            .await
            .unwrap_or_else(|response| panic!("{response:?}"));
        assert!(matches!(command, super::LocalCommand::Status));
    }

    #[tokio::test]
    async fn rejects_a_local_request_that_never_terminates() {
        // A viewer-group member on the shared socket must not be able to grow
        // the daemon's memory with one endless line.
        let oversized =
            vec![b'x'; usize::try_from(MAX_LOCAL_REQUEST_BYTES).unwrap_or(usize::MAX) + 1];
        let Err(response) = read_request(&oversized).await else {
            panic!("an unterminated oversized request must be rejected");
        };
        assert!(!response.ok);
        assert!(
            response
                .error
                .unwrap_or_default()
                .contains("without a newline")
        );
    }

    #[tokio::test]
    async fn rejects_an_empty_local_request() {
        let Err(response) = read_request(b"").await else {
            panic!("an empty request must be rejected");
        };
        assert!(!response.ok);
    }

    #[cfg(target_os = "linux")]
    use super::local_socket_candidates_with_runtime_socket;
    #[cfg(unix)]
    use super::{AppPaths, local_socket_candidates};

    #[test]
    #[cfg(unix)]
    fn explicit_socket_does_not_fall_back_to_another_daemon() {
        let explicit = tempfile::tempdir()
            .unwrap_or_else(|error| panic!("{error}"))
            .path()
            .join("explicit.sock");
        let paths = AppPaths {
            config: PathBuf::from("/unused/config"),
            data: PathBuf::from("/unused/data"),
            state: PathBuf::from("/unused/state"),
            log: PathBuf::from("/unused/log"),
            local_socket: explicit.clone(),
        };
        let candidates = local_socket_candidates(&paths, true);

        assert_eq!(candidates, vec![explicit]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn discovers_a_user_systemd_socket_before_the_state_socket() {
        let paths = AppPaths {
            config: PathBuf::from("/unused/config"),
            data: PathBuf::from("/unused/data"),
            state: PathBuf::from("/unused/state"),
            log: PathBuf::from("/unused/log"),
            local_socket: PathBuf::from("/home/genm/.local/state/rackio/agent.sock"),
        };
        let user_runtime_socket = PathBuf::from("/run/user/1000/rackio/agent.sock");

        let candidates = local_socket_candidates_with_runtime_socket(
            &paths,
            false,
            Some(user_runtime_socket.clone()),
        );

        assert_eq!(
            candidates,
            vec![
                PathBuf::from("/run/rackio/agent.sock"),
                user_runtime_socket,
                paths.local_socket,
            ]
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn does_not_duplicate_a_user_runtime_socket_used_as_the_state_socket() {
        let user_runtime_socket = PathBuf::from("/run/user/1000/rackio/agent.sock");
        let paths = AppPaths {
            config: PathBuf::from("/unused/config"),
            data: PathBuf::from("/unused/data"),
            state: PathBuf::from("/unused/state"),
            log: PathBuf::from("/unused/log"),
            local_socket: user_runtime_socket.clone(),
        };

        let candidates = local_socket_candidates_with_runtime_socket(
            &paths,
            false,
            Some(user_runtime_socket.clone()),
        );

        assert_eq!(
            candidates,
            vec![PathBuf::from("/run/rackio/agent.sock"), user_runtime_socket]
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn ignores_a_relative_user_runtime_socket() {
        let paths = AppPaths {
            config: PathBuf::from("/unused/config"),
            data: PathBuf::from("/unused/data"),
            state: PathBuf::from("/unused/state"),
            log: PathBuf::from("/unused/log"),
            local_socket: PathBuf::from("/home/genm/.local/state/rackio/agent.sock"),
        };

        let candidates = local_socket_candidates_with_runtime_socket(
            &paths,
            false,
            Some(PathBuf::from("relative/runtime")),
        );

        assert_eq!(
            candidates,
            vec![PathBuf::from("/run/rackio/agent.sock"), paths.local_socket,]
        );
    }
}
