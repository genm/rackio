mod remote;
mod runtime;

use clap::{Parser, Subcommand};
use remote::RemoteHistoryResolution;
use runtime::{LocalCommand, app_paths, request_local, run_daemon};

#[derive(Debug, Parser)]
#[command(name = "rackio", version, about = "P2P system monitor agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Daemon,
    Status,
    Fleet,
    History {
        endpoint_id: String,
        #[arg(long, default_value_t = 24, value_parser = clap::value_parser!(u16).range(1..=168))]
        hours: u16,
        /// `minute` returns one averaged row per minute of retention; `raw`
        /// returns the two-second samples for as far back as raw retention
        /// lasts.
        #[arg(long, default_value = "minute", value_parser = ["minute", "raw"])]
        resolution: String,
    },
    Pairing {
        #[command(subcommand)]
        command: PairingCommand,
    },
    /// Manage the machines this viewer is paired with.
    Machine {
        #[command(subcommand)]
        command: MachineCommand,
    },
    Peer {
        #[command(subcommand)]
        command: PeerCommand,
    },
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
    /// Inspect and change this machine's local health thresholds.
    Alerts {
        #[command(subcommand)]
        command: AlertCommand,
    },
    /// Control the fixed UDP port this machine listens on.
    ListenPort {
        #[command(subcommand)]
        command: ListenPortCommand,
    },
    /// Manage addresses this machine cannot observe itself, such as a
    /// router's forwarded address.
    AdvertiseAddress {
        #[command(subcommand)]
        command: AdvertiseAddressCommand,
    },
    Doctor,
}

#[derive(Debug, Subcommand)]
enum PairingCommand {
    Create,
    Import { bundle: String },
}

#[derive(Debug, Subcommand)]
enum MachineCommand {
    /// Stop watching the machine and delete its pairing record from this
    /// viewer.
    ///
    /// The machine's own agent is untouched: it keeps its metrics, history and
    /// peer list, and only notices that this viewer stopped connecting. Remove
    /// this viewer there with `rackio peer revoke` if it should be denied too.
    Remove { endpoint_id: String },
}

#[derive(Debug, Subcommand)]
enum PeerCommand {
    List,
    Revoke { endpoint_id: String },
}

#[derive(Debug, Subcommand)]
enum AlertCommand {
    /// Show every effective rule, including the ones switched off.
    List,
    /// Change one rule. Omitted options keep their current value, and a rule
    /// Rackio does not ship needs `--metric`, `--comparison`, `--threshold`
    /// and `--severity` the first time it is defined.
    Set {
        id: String,
        #[arg(long, value_parser = finite_threshold)]
        threshold: Option<f64>,
        /// How many samples in a row, nominally two seconds apart, must meet the
        /// condition.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        samples: Option<u32>,
        #[arg(long, value_parser = ["warning", "critical"])]
        severity: Option<String>,
        #[arg(long, value_parser = rackio_core::ALERT_METRICS)]
        metric: Option<String>,
        #[arg(long, value_parser = ["at-or-above", "at-or-below"])]
        comparison: Option<String>,
    },
    /// Switch one rule off without losing its level.
    Disable { id: String },
    /// Switch one rule back on.
    Enable { id: String },
    /// Drop changes to one rule, or to every rule, restoring shipped levels.
    Reset {
        /// Omit to reset every rule on this machine.
        id: Option<String>,
    },
    /// Stop evaluating local thresholds on this machine entirely.
    Off,
    /// Evaluate local thresholds again.
    On,
}

#[derive(Debug, Subcommand)]
enum ListenPortCommand {
    /// Set a fixed listen port, or pass `ephemeral` to let the OS choose one.
    ///
    /// A fixed port keeps this machine's direct addresses stable across
    /// restarts, so already paired viewers reconnect without re-pairing.
    Set { port: String },
}

#[derive(Debug, Subcommand)]
enum AdvertiseAddressCommand {
    /// Advertise `IP:PORT` to viewers paired from now on.
    ///
    /// Use it for an address this machine cannot see on its own interfaces,
    /// such as the address a router forwards to it. Rackio stores the value as
    /// given: it never probes, resolves or corrects it, so an address that is
    /// wrong is simply an unreachable candidate.
    Add { address: String },
    /// Stop advertising `IP:PORT`. Already paired viewers keep the addresses
    /// they were given.
    Remove { address: String },
    /// List the advertised addresses this machine is configured with.
    List,
}

#[derive(Debug, Subcommand)]
enum RelayCommand {
    /// Set a self-hosted relay URL, or pass `direct-only` to remove it.
    Set {
        url: String,
        /// PEM file holding the certificate authority that signs the relay's
        /// TLS certificate.
        ///
        /// Use it for a relay on an internal network, whose certificate no
        /// public authority would ever issue. It *replaces* the public root
        /// set for relay connections, so the relay must present a certificate
        /// this authority signed. Without it the relay must present a publicly
        /// trusted certificate.
        ///
        /// Give an absolute path: the daemon reads the file, and it does so
        /// from its own working directory, not the shell's. `direct-only`
        /// clears the relay and this anchor together.
        #[arg(long, value_name = "PATH")]
        ca_certificate: Option<std::path::PathBuf>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let paths = app_paths()?;
    match Cli::parse().command {
        Command::Daemon => run_daemon(paths).await?,
        Command::Status => print_response(request_local(&paths, LocalCommand::Status).await?)?,
        Command::Fleet => {
            print_response(request_local(&paths, LocalCommand::FleetSnapshot).await?)?;
        }
        Command::History {
            endpoint_id,
            hours,
            resolution,
        } => {
            print_response(
                request_local(&paths, history_request(endpoint_id, hours, &resolution)).await?,
            )?;
        }
        Command::Pairing {
            command: PairingCommand::Create,
        } => print_response(request_local(&paths, LocalCommand::PairingCreate).await?)?,
        Command::Pairing {
            command: PairingCommand::Import { bundle },
        } => {
            print_response(request_local(&paths, LocalCommand::PairingImport { bundle }).await?)?;
        }
        Command::Machine {
            command: MachineCommand::Remove { endpoint_id },
        } => {
            print_response(
                request_local(&paths, LocalCommand::MachineRemove { endpoint_id }).await?,
            )?;
        }
        Command::Peer {
            command: PeerCommand::List,
        } => print_response(request_local(&paths, LocalCommand::PeerList).await?)?,
        Command::Peer {
            command: PeerCommand::Revoke { endpoint_id },
        } => {
            print_response(request_local(&paths, LocalCommand::PeerRevoke { endpoint_id }).await?)?;
        }
        Command::Relay {
            command:
                RelayCommand::Set {
                    url,
                    ca_certificate,
                },
        } => print_response(request_local(&paths, relay_request(url, ca_certificate)).await?)?,
        Command::ListenPort {
            command: ListenPortCommand::Set { port },
        } => print_response(request_local(&paths, listen_port_request(&port)?).await?)?,
        Command::Alerts { command } => {
            let alert = alert_request(command);
            let command = LocalCommand::Alerts {
                alert,
                expected_revision: None,
            };
            print_response(request_local(&paths, command).await?)?;
        }
        Command::AdvertiseAddress { command } => {
            print_response(request_local(&paths, advertise_request(command)).await?)?;
        }
        Command::Doctor => print_response(request_local(&paths, LocalCommand::Doctor).await?)?,
    }
    Ok(())
}

/// A CA passed alongside `direct-only` is forwarded rather than dropped here,
/// so the daemon refuses it by name. Discarding it quietly would report success
/// for a pin that was never stored.
fn relay_request(url: String, ca_certificate: Option<std::path::PathBuf>) -> LocalCommand {
    LocalCommand::RelaySet {
        expected_revision: None,
        relay_url: (url != "direct-only").then_some(url),
        ca_certificate,
    }
}

fn listen_port_request(port: &str) -> anyhow::Result<LocalCommand> {
    let bind_port = if port == "ephemeral" {
        None
    } else {
        Some(port.parse::<u16>().map_err(|_| {
            anyhow::anyhow!("listen port must be a number from 1 to 65535, or `ephemeral`")
        })?)
    };
    Ok(LocalCommand::BindPortSet {
        expected_revision: None,
        bind_port,
    })
}

fn advertise_request(command: AdvertiseAddressCommand) -> LocalCommand {
    match command {
        AdvertiseAddressCommand::Add { address } => LocalCommand::AdvertiseAddressAdd {
            expected_revision: None,
            address,
        },
        AdvertiseAddressCommand::Remove { address } => LocalCommand::AdvertiseAddressRemove {
            expected_revision: None,
            address,
        },
        AdvertiseAddressCommand::List => LocalCommand::AdvertiseAddressList,
    }
}

/// Build the history query for the range the operator asked for. `minute` is
/// the default because a week of two-second samples is not a table anyone
/// scrolls; `raw` exists for short windows where the real cadence matters.
fn history_request(endpoint_id: String, hours: u16, resolution: &str) -> LocalCommand {
    let to_ms = rackio_core::wall_now_ms();
    let from_ms = to_ms.saturating_sub(i64::from(hours) * 60 * 60 * 1_000);
    LocalCommand::QueryHistory {
        endpoint_id,
        from_ms,
        to_ms,
        resolution: if resolution == "raw" {
            RemoteHistoryResolution::Raw
        } else {
            RemoteHistoryResolution::Minute
        },
    }
}

/// Translate the operator's wording into the daemon's threshold command.
fn alert_request(command: AlertCommand) -> runtime::AlertCommand {
    match command {
        AlertCommand::List => runtime::AlertCommand::List,
        AlertCommand::Set {
            id,
            threshold,
            samples,
            severity,
            metric,
            comparison,
        } => runtime::AlertCommand::Set {
            id,
            metric,
            comparison: comparison.as_deref().map(comparison_from),
            threshold,
            consecutive_samples: samples,
            severity: severity.as_deref().map(severity_from),
        },
        AlertCommand::Disable { id } => runtime::AlertCommand::RuleEnabled { id, enabled: false },
        AlertCommand::Enable { id } => runtime::AlertCommand::RuleEnabled { id, enabled: true },
        AlertCommand::Reset { id } => runtime::AlertCommand::Reset { id },
        AlertCommand::Off => runtime::AlertCommand::Enabled { enabled: false },
        AlertCommand::On => runtime::AlertCommand::Enabled { enabled: true },
    }
}

/// Reject `nan` and `inf` here, at the boundary that can still explain itself.
///
/// JSON has no way to carry them, so a non-finite threshold would reach the
/// daemon as an absent field and be reported as a successful change that
/// changed nothing.
fn finite_threshold(value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("`{value}` is not a number"))?;
    if parsed.is_finite() {
        Ok(parsed)
    } else {
        Err(format!("`{value}` is not a finite threshold"))
    }
}

/// The CLI spells the comparison the way an operator reads a threshold; clap
/// has already rejected anything else.
fn comparison_from(value: &str) -> rackio_core::Comparison {
    if value == "at-or-below" {
        rackio_core::Comparison::LessThanOrEqual
    } else {
        rackio_core::Comparison::GreaterThanOrEqual
    }
}

fn severity_from(value: &str) -> rackio_core::NodeState {
    if value == "critical" {
        rackio_core::NodeState::Critical
    } else {
        rackio_core::NodeState::Warning
    }
}

fn print_response(response: runtime::LocalResponse) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(&response)?);
    if response.ok {
        Ok(())
    } else {
        anyhow::bail!(
            "{}",
            response
                .error
                .unwrap_or_else(|| String::from("daemon request failed"))
        )
    }
}
