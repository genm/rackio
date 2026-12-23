//! Metric sampling, persistence batching, and health-state projection.

use std::{sync::Arc, time::Duration};

use rackio_core::{MetricSample, NodeState};
use rackio_iroh::NodeRuntime;
use tokio::{
    sync::watch,
    time::{Instant, MissedTickBehavior},
};

/// How often the sampler collects, and so how long one "consecutive sample" of
/// an alert rule nominally lasts. Operator surfaces derive a rule's nominal
/// duration from this rather than assuming a cadence of their own. A delayed
/// reading stretches the real duration; it is never made up by reading faster.
pub(super) const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

/// The single owner of the published node state and its detail lines.
///
/// Degradation still wins: a machine whose collector, storage or remote
/// listener is broken is reported as `Degraded` rather than as a threshold
/// verdict, because the underlying data is no longer trustworthy. Once every
/// subsystem is healthy again the state is the worst active alert severity, so
/// clearing a degradation flag can never claim `Healthy` while an operator
/// threshold is still breached.
///
/// `details` is derived here rather than appended to from each call site. The
/// viewer shows the first line, so a degradation discovered after an alert was
/// raised would otherwise leave a machine reading `degraded` while displaying
/// a disk percentage as its explanation. Degradation lines therefore always
/// lead, and no line can outlive the condition that produced it.
fn project_health(
    health: &mut rackio_core::HealthSnapshot,
    severity: Option<NodeState>,
    alert_details: &[String],
) {
    let degraded = [
        (health.collector_degraded, "collector_degraded"),
        (health.storage_degraded, "storage_degraded"),
        (health.remote_listener_degraded, "remote_listener_degraded"),
    ];
    health.details = degraded
        .into_iter()
        .filter(|&(active, _)| active)
        .map(|(_, token)| String::from(token))
        .chain(alert_details.iter().cloned())
        .collect();
    health.state = if health.collector_degraded
        || health.storage_degraded
        || health.remote_listener_degraded
    {
        NodeState::Degraded
    } else {
        severity.unwrap_or(NodeState::Healthy)
    };
}

/// Reflect the collector's own errors in the published health snapshot, and
/// clear them again once every source reads.
async fn apply_health(
    runtime: &NodeRuntime,
    errors: &[rackio_core::CollectorError],
    severity: Option<NodeState>,
    alert_details: &[String],
    pressures: Vec<rackio_core::ResourcePressure>,
) {
    let degraded = !errors.is_empty();
    let mut health = runtime.health.write().await;
    if degraded && !health.collector_degraded {
        tracing::warn!(
            sources = ?errors.iter().map(|error| error.source.as_str()).collect::<Vec<_>>(),
            "one or more metric sources are unreadable on this host"
        );
    }
    health.collector_degraded = degraded;
    // Published under any state: a full disk is a common reason for storage to
    // degrade, and `Degraded` alone would hide it.
    health.pressures = pressures;
    project_health(&mut health, severity, alert_details);
}

/// Commit whatever is buffered so a graceful stop does not discard history.
/// A failure here is reported, never presented as a successful flush.
async fn flush_pending(runtime: &NodeRuntime, pending: &mut Vec<rackio_core::MetricSample>) {
    if pending.is_empty() {
        return;
    }
    match runtime.store.lock().await.insert_batch(pending) {
        Ok(()) => {
            tracing::info!(
                samples = pending.len(),
                "flushed buffered samples on shutdown"
            );
            pending.clear();
        }
        Err(error) => tracing::error!(
            error = %error,
            samples = pending.len(),
            "failed to flush buffered samples on shutdown; this history is lost"
        ),
    }
}

/// Record each alert transition.
///
/// A raised alert is the event an operator is waiting for, so it is logged at
/// warn even when its severity is only `Warning`; the transition that clears it
/// stays at info. The detail distinguishes measured recovery from an
/// unavailable metric.
fn log_transitions(signals: &[rackio_core::AlertSignal]) {
    for signal in signals {
        if signal.active {
            tracing::warn!(
                rule = %signal.rule_id,
                severity = ?signal.severity,
                detail = %signal.detail,
                "local health threshold crossed"
            );
        } else {
            tracing::info!(
                rule = %signal.rule_id,
                detail = %signal.detail,
                "local health threshold cleared"
            );
        }
    }
}

/// Collect, evaluate, publish and store one sample per tick until shutdown.
///
/// `collect` takes one reading. It is a parameter so that tests can stall it
/// against a paused clock.
pub(super) async fn sample_loop(
    runtime: Arc<NodeRuntime>,
    mut collect: impl FnMut() -> MetricSample + Send + 'static,
    alert_rules: watch::Receiver<Vec<rackio_core::AlertRule>>,
    latest: watch::Sender<Option<rackio_core::MetricSample>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let clock = rackio_core::Clock::new();
    let mut alerts = rackio_core::AlertEvaluator::default();
    tokio::time::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL).await;
    let mut ticker = tokio::time::interval(SAMPLE_INTERVAL);
    // Alert rules count samples, so each one has to stand for its own period.
    // The default behavior replays every missed tick back to back, which lets a
    // single stall satisfy a rule meant to need several spaced observations.
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut pending = Vec::with_capacity(5);
    let mut prune_counter = 0_u16;
    loop {
        tokio::select! {
            // After a stall both branches can be ready. Stopping comes first.
            biased;
            changed = shutdown.changed() => {
                // A closed sender means the daemon is going away too.
                if changed.is_err() || *shutdown.borrow() {
                    flush_pending(&runtime, &mut pending).await;
                    return;
                }
                continue;
            }
            _ = ticker.tick() => {}
        }
        let started = Instant::now();
        // The refresh inside `sample` is a burst of blocking syscalls — on
        // macOS the disk and sensor reads go through mach RPCs that can take
        // over a second. Run it off the async workers so a slow refresh never
        // delays the QUIC endpoint this daemon serves: a stalled endpoint
        // inflates the RTT viewers measure and destabilises their path choice.
        let sample = match tokio::task::spawn_blocking(move || {
            let sample = collect();
            (sample, collect)
        })
        .await
        {
            Ok((sample, returned)) => {
                collect = returned;
                sample
            }
            Err(error) => {
                if let Ok(panic) = error.try_into_panic() {
                    std::panic::resume_unwind(panic);
                }
                // Only runtime teardown cancels a blocking task before it
                // starts; there is no tick to continue into.
                tracing::warn!("sampling stopped: the runtime is shutting down");
                return;
            }
        };
        // `Delay` still fires the one overdue tick immediately, and a stalled
        // collection may have taken its reading only just now. Wait a full
        // period from here instead. The run so far is kept: a host that always
        // collects slowly must still be able to raise an alert.
        if started.elapsed() >= SAMPLE_INTERVAL {
            ticker.reset();
        }
        // Re-read every tick: `rackio alerts` retunes a threshold on a running
        // daemon, and the evaluator drops the state of a rule that is gone.
        let rules = alert_rules.borrow().clone();
        log_transitions(&alerts.evaluate(&sample, &rules));
        // Every state decision in this tick, including the recovery branches
        // below, is derived from this one reading.
        let severity = alerts.worst_active_severity();
        let alert_details = alerts.active_details();
        // A source the collector could not read must be visible as a degraded
        // collector, not hidden behind an otherwise healthy snapshot.
        let pressures = alerts.pressures(&rules);
        apply_health(
            &runtime,
            &sample.errors,
            severity,
            &alert_details,
            pressures,
        )
        .await;
        let _ = latest.send(Some(sample.clone()));
        runtime
            .trend
            .write()
            .await
            .push(rackio_core::TrendSample::from(&sample));
        pending.push(sample);
        if pending.len() >= 5 {
            let store_result = runtime.store.lock().await.insert_batch(&pending);
            match store_result {
                Ok(()) => {
                    pending.clear();
                    let mut health = runtime.health.write().await;
                    if health.storage_degraded {
                        health.storage_degraded = false;
                        project_health(&mut health, severity, &alert_details);
                    }
                }
                Err(error) => {
                    // A failed disk must not turn the live sampler into an unbounded queue.
                    pending.clear();
                    let mut health = runtime.health.write().await;
                    health.storage_degraded = true;
                    project_health(&mut health, severity, &alert_details);
                    tracing::error!(error = %error, "metric storage is degraded; live sampling continues");
                }
            }
        }
        prune_counter = prune_counter.saturating_add(1);
        if prune_counter >= 300 {
            prune_counter = 0;
            if let Err(error) = runtime
                .store
                .lock()
                .await
                // Monotonic: a forward clock step must not delete the whole
                // history, and a backward one must not stop pruning.
                .prune(clock.now_ms())
            {
                let mut health = runtime.health.write().await;
                health.storage_degraded = true;
                project_health(&mut health, severity, &alert_details);
                tracing::warn!(error = %error, "metric history pruning failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc as std_mpsc};

    use rackio_core::{
        AlertRule, Comparison, HealthSnapshot, HistoryResolution, MetricSample, MetricStore,
        TrendWindow,
    };
    use rackio_iroh::{NodeRuntime, PairingManager, PairingMdnsState, PeerRegistry};
    use tokio::{
        sync::{Mutex, RwLock, mpsc, watch},
        task::JoinHandle,
        time::{Instant, advance},
    };

    use super::{NodeState, SAMPLE_INTERVAL, project_health, sample_loop};

    const HIGH: f32 = 99.0;
    const LOW: f32 = 1.0;

    /// The real loop, driven by a collector that blocks until the test hands it
    /// a reading. The paused clock cannot advance on its own while a collection
    /// is outstanding, so each test decides exactly how long one takes.
    struct Sampler {
        runtime: Arc<NodeRuntime>,
        started: mpsc::UnboundedReceiver<Instant>,
        // Dropping this releases a blocked collector, so a failed assertion
        // cannot leave the test runtime waiting for it.
        readings: std_mpsc::Sender<f32>,
        latest: watch::Receiver<Option<MetricSample>>,
        shutdown: watch::Sender<bool>,
        task: JoinHandle<()>,
        _rules: watch::Sender<Vec<AlertRule>>,
        _directory: tempfile::TempDir,
    }

    impl Sampler {
        fn start(consecutive_samples: u32) -> Self {
            let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
            let (latest_tx, latest) = watch::channel(None);
            let runtime = Arc::new(NodeRuntime {
                info: super::super::node_info(uuid::Uuid::new_v4(), Vec::new()),
                health: RwLock::new(healthy()),
                latest: latest.clone(),
                trend: RwLock::new(TrendWindow::default()),
                store: Mutex::new(
                    MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}")),
                ),
                pairing: std::sync::Mutex::new(PairingManager::default()),
                pairing_mdns: Arc::new(PairingMdnsState::default()),
                peers: PeerRegistry::load(directory.path().join("peers.json"))
                    .unwrap_or_else(|error| panic!("{error}")),
                active_connections: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            });
            let (rules, rules_rx) = watch::channel(vec![AlertRule {
                id: String::from("cpu"),
                metric: String::from("cpu_percent"),
                comparison: Comparison::GreaterThanOrEqual,
                threshold: 90.0,
                consecutive_samples,
                severity: NodeState::Warning,
            }]);
            let (shutdown, shutdown_rx) = watch::channel(false);
            let (started_tx, started) = mpsc::unbounded_channel();
            let (readings, readings_rx) = std_mpsc::channel();
            let mut sequence = 0;
            let collect = move || {
                let _ = started_tx.send(Instant::now());
                let cpu = readings_rx.recv().unwrap_or(LOW);
                sequence += 1;
                sample(sequence, cpu)
            };
            let task = tokio::spawn(sample_loop(
                Arc::clone(&runtime),
                collect,
                rules_rx,
                latest_tx,
                shutdown_rx,
            ));
            Self {
                runtime,
                started,
                readings,
                latest,
                shutdown,
                task,
                _rules: rules,
                _directory: directory,
            }
        }

        async fn collection_started(&mut self) -> Instant {
            self.started
                .recv()
                .await
                .unwrap_or_else(|| panic!("the sampler stopped collecting"))
        }

        /// Hand the blocked collector its reading and wait until the loop has
        /// published it. Health is written first, so it is current afterwards.
        async fn finish(&mut self, cpu: f32) {
            self.readings
                .send(cpu)
                .unwrap_or_else(|error| panic!("{error}"));
            self.latest
                .changed()
                .await
                .unwrap_or_else(|error| panic!("{error}"));
        }

        /// One collection that takes `duration`; returns when it started.
        async fn collect(&mut self, cpu: f32, duration: std::time::Duration) -> Instant {
            let started = self.collection_started().await;
            advance(duration).await;
            self.finish(cpu).await;
            started
        }

        async fn quick(&mut self, cpu: f32) -> Instant {
            self.collect(cpu, std::time::Duration::ZERO).await
        }

        async fn state(&self) -> NodeState {
            self.runtime.health.read().await.state
        }
    }

    fn sample(sequence: u64, cpu: f32) -> MetricSample {
        MetricSample {
            timestamp_ms: i64::try_from(sequence).unwrap_or(i64::MAX),
            sequence,
            cpu_percent: Some(cpu),
            memory_used_bytes: None,
            memory_total_bytes: None,
            swap_used_bytes: None,
            swap_total_bytes: None,
            disks: Vec::new(),
            network: None,
            temperature: None,
            uptime_seconds: 1,
            errors: Vec::new(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_sustained_reading_at_the_normal_cadence_raises() {
        let mut sampler = Sampler::start(3);

        let first = sampler.quick(HIGH).await;
        sampler.quick(HIGH).await;
        assert_eq!(sampler.state().await, NodeState::Healthy);
        let third = sampler.quick(HIGH).await;

        assert_eq!(sampler.state().await, NodeState::Warning);
        assert_eq!((third - first).as_secs(), 2 * SAMPLE_INTERVAL.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn one_low_reading_breaks_the_run() {
        let mut sampler = Sampler::start(3);

        for cpu in [HIGH, HIGH, LOW, HIGH, HIGH] {
            sampler.quick(cpu).await;
            assert_eq!(sampler.state().await, NodeState::Healthy);
        }
        sampler.quick(HIGH).await;

        assert_eq!(sampler.state().await, NodeState::Warning);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_collection_is_not_followed_by_a_catch_up_burst() {
        let mut sampler = Sampler::start(3);

        let stalled = sampler.collect(HIGH, SAMPLE_INTERVAL * 5).await;
        let mut previous = stalled + SAMPLE_INTERVAL * 5;
        for expected in [NodeState::Healthy, NodeState::Warning] {
            let started = sampler.quick(HIGH).await;
            assert!(
                started - previous >= SAMPLE_INTERVAL,
                "a reading counted {:?} after the one before it",
                started - previous
            );
            assert_eq!(sampler.state().await, expected);
            previous = started;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stall_outside_the_collector_is_not_followed_by_a_catch_up_burst() {
        let mut sampler = Sampler::start(1);
        for _ in 0..4 {
            sampler.quick(LOW).await;
        }
        // The fifth sample commits the batch, so holding the store stalls the
        // loop after its collection already finished.
        let runtime = Arc::clone(&sampler.runtime);
        let store = runtime.store.lock().await;
        sampler.quick(LOW).await;
        advance(SAMPLE_INTERVAL * 5).await;
        drop(store);

        let overdue = sampler.quick(LOW).await;
        let next = sampler.quick(LOW).await;

        assert!(next - overdue >= SAMPLE_INTERVAL, "{:?}", next - overdue);
    }

    #[tokio::test(start_paused = true)]
    async fn a_collection_within_its_period_keeps_the_nominal_cadence() {
        let mut sampler = Sampler::start(3);
        let duration = SAMPLE_INTERVAL * 3 / 4;

        let first = sampler.collect(HIGH, duration).await;
        sampler.collect(HIGH, duration).await;
        let third = sampler.collect(HIGH, duration).await;

        assert_eq!((third - first).as_secs(), 2 * SAMPLE_INTERVAL.as_secs());
        assert_eq!(sampler.state().await, NodeState::Warning);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_whose_every_collection_overruns_still_raises() {
        // A saturated machine is the likeliest to collect slowly. Restarting
        // the run on every overrun would silence it exactly when it matters.
        let mut sampler = Sampler::start(3);

        for _ in 0..3 {
            assert_eq!(sampler.state().await, NodeState::Healthy);
            sampler.collect(HIGH, SAMPLE_INTERVAL * 3 / 2).await;
        }

        assert_eq!(sampler.state().await, NodeState::Warning);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stall_does_not_clear_an_active_alert() {
        let mut sampler = Sampler::start(2);
        sampler.quick(HIGH).await;
        sampler.quick(HIGH).await;
        assert_eq!(sampler.state().await, NodeState::Warning);

        sampler.collect(HIGH, SAMPLE_INTERVAL * 5).await;
        assert_eq!(sampler.state().await, NodeState::Warning);

        sampler.quick(LOW).await;
        assert_eq!(sampler.state().await, NodeState::Healthy);
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_during_a_stalled_collection_flushes_without_collecting_again() {
        let mut sampler = Sampler::start(3);
        sampler.collection_started().await;
        advance(SAMPLE_INTERVAL * 5).await;
        sampler
            .shutdown
            .send(true)
            .unwrap_or_else(|error| panic!("{error}"));

        sampler.finish(HIGH).await;
        (&mut sampler.task)
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(sampler.started.try_recv().is_err(), "collected after stop");
        let stored = sampler
            .runtime
            .store
            .lock()
            .await
            .query(0, i64::MAX, HistoryResolution::Raw)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(stored.len(), 1);
    }

    fn healthy() -> HealthSnapshot {
        HealthSnapshot {
            state: NodeState::Healthy,
            collector_degraded: false,
            storage_degraded: false,
            remote_listener_degraded: false,
            details: Vec::new(),
            pressures: Vec::new(),
        }
    }

    fn disk_alert() -> Vec<String> {
        vec![String::from(
            "Disk /data 93% is at or above the warning threshold of 90%",
        )]
    }

    #[test]
    fn storage_recovery_keeps_an_active_alert_severity() {
        // A recovered disk must not erase a threshold breach that is still live.
        let mut health = healthy();
        health.storage_degraded = true;
        project_health(&mut health, Some(NodeState::Critical), &disk_alert());
        assert_eq!(health.state, NodeState::Degraded);

        health.storage_degraded = false;
        project_health(&mut health, Some(NodeState::Critical), &disk_alert());

        assert_eq!(health.state, NodeState::Critical);
        assert_eq!(health.details, disk_alert());
    }

    #[test]
    fn collector_recovery_keeps_an_active_alert_severity() {
        let mut health = healthy();
        health.collector_degraded = true;
        health.state = NodeState::Degraded;

        health.collector_degraded = false;
        project_health(&mut health, Some(NodeState::Warning), &disk_alert());

        assert_eq!(health.state, NodeState::Warning);
    }

    #[test]
    fn degradation_outranks_an_alert_severity() {
        let mut health = healthy();
        health.storage_degraded = true;

        project_health(&mut health, Some(NodeState::Critical), &disk_alert());

        assert_eq!(health.state, NodeState::Degraded);
    }

    #[test]
    fn recovery_without_an_active_alert_reports_healthy() {
        let mut health = healthy();
        health.state = NodeState::Degraded;

        project_health(&mut health, None, &[]);

        assert_eq!(health.state, NodeState::Healthy);
        assert_eq!(health.details, Vec::<String>::new());
    }

    #[test]
    fn a_degradation_detail_leads_the_alert_lines_that_preceded_it() {
        // The viewer displays the first detail line beside the state. A machine
        // reading `degraded` while explaining itself with a disk percentage
        // would send the operator after the wrong problem.
        let mut health = healthy();
        project_health(&mut health, Some(NodeState::Warning), &disk_alert());
        assert_eq!(health.details, disk_alert());

        health.collector_degraded = true;
        project_health(&mut health, Some(NodeState::Warning), &disk_alert());

        assert_eq!(health.state, NodeState::Degraded);
        assert_eq!(
            health.details.first().map(String::as_str),
            Some("collector_degraded")
        );
        assert_eq!(health.details.len(), 2, "the live alert stays visible too");
    }

    #[test]
    fn a_cleared_alert_leaves_no_detail_line_behind() {
        // Details are derived, never accumulated: a stale line would keep
        // reporting a full disk after the space was freed.
        let mut health = healthy();
        health.storage_degraded = true;
        project_health(&mut health, Some(NodeState::Warning), &disk_alert());
        assert_eq!(health.details.len(), 2);

        health.storage_degraded = false;
        project_health(&mut health, None, &[]);

        assert_eq!(health.details, Vec::<String>::new());
        assert_eq!(health.state, NodeState::Healthy);
    }

    #[test]
    fn every_active_degradation_is_named_once() {
        let mut health = healthy();
        health.collector_degraded = true;
        health.storage_degraded = true;
        health.remote_listener_degraded = true;

        project_health(&mut health, None, &[]);
        project_health(&mut health, None, &[]);

        assert_eq!(
            health.details,
            vec![
                String::from("collector_degraded"),
                String::from("storage_degraded"),
                String::from("remote_listener_degraded"),
            ]
        );
    }
}
