use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use thiserror::Error;

use crate::{DiskMetric, MetricSample, NetworkMetric, TemperatureMetric};

const RAW_RETENTION_MS: i64 = 24 * 60 * 60 * 1_000;
const MINUTE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
const MINUTE_MS: i64 = 60 * 1_000;
const SIZE_CAP_BYTES: i64 = 64 * 1_024 * 1_024;
const SAMPLE_INTERVAL_MS: i64 = 2_000;

/// The most rows any resolution can hold under the retention contract:
/// 24 hours of two-second raw samples. Minute history retains seven days,
/// which is far fewer rows, so this bounds both without truncating a
/// legitimate range.
pub const MAX_QUERY_ROWS: usize = 24 * 60 * 60 * 1_000 / 2_000;

// Keep the literal above tied to the retention contract it is derived from.
const _: () = assert!(
    (RAW_RETENTION_MS / SAMPLE_INTERVAL_MS) == 43_200 && MAX_QUERY_ROWS == 43_200,
    "MAX_QUERY_ROWS must stay equal to the raw retention divided by the sample interval"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryResolution {
    Raw,
    Minute,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("stored metric JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
}

pub struct MetricStore {
    connection: Connection,
    /// The physical bound [`MetricStore::prune`] enforces. Production always
    /// uses [`SIZE_CAP_BYTES`]; only tests lower it, because building a store
    /// past the shipped 64 MiB cap costs far more than the behaviour it proves.
    size_cap_bytes: i64,
}

impl MetricStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let connection = Connection::open(path)?;
        Self::from_connection(connection)
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(connection: Connection) -> Result<Self, StoreError> {
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS metric_samples (
                timestamp_ms INTEGER PRIMARY KEY,
                sample_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS minute_metrics (
                minute_ms INTEGER PRIMARY KEY,
                sample_count INTEGER NOT NULL,
                cpu_count INTEGER NOT NULL,
                cpu_sum REAL,
                memory_used_count INTEGER NOT NULL,
                memory_used_sum INTEGER,
                rx_count INTEGER NOT NULL,
                rx_sum INTEGER,
                tx_count INTEGER NOT NULL,
                tx_sum INTEGER,
                disk_count INTEGER NOT NULL DEFAULT 0,
                disk_used_sum INTEGER,
                disk_total_sum INTEGER,
                temp_count INTEGER NOT NULL DEFAULT 0,
                temp_sum REAL,
                swap_count INTEGER NOT NULL DEFAULT 0,
                swap_used_sum INTEGER,
                swap_total_sum INTEGER,
                last_sample_json TEXT NOT NULL
            );
            ",
        )?;
        migrate_minute_metrics_columns(&connection)?;
        Ok(Self {
            connection,
            size_cap_bytes: SIZE_CAP_BYTES,
        })
    }

    #[cfg(test)]
    fn with_size_cap_bytes(mut self, size_cap_bytes: i64) -> Self {
        self.size_cap_bytes = size_cap_bytes;
        self
    }

    pub fn insert_batch(&mut self, samples: &[MetricSample]) -> Result<(), StoreError> {
        let transaction = self.connection.transaction()?;
        for sample in samples {
            let json = serde_json::to_string(sample)?;
            // `INSERT OR REPLACE` silently overwrote an existing row, so a
            // backward clock step could destroy already-persisted history.
            // Keep the first sample recorded for a millisecond instead.
            let inserted = transaction.execute(
                "INSERT INTO metric_samples(timestamp_ms, sample_json) VALUES (?1, ?2)
                 ON CONFLICT(timestamp_ms) DO NOTHING",
                params![sample.timestamp_ms, json],
            )?;
            if inserted == 0 {
                // Counting it in the minute aggregate anyway would double-count
                // a sample that raw history stores once.
                continue;
            }

            let minute_ms = sample.timestamp_ms.div_euclid(MINUTE_MS) * MINUTE_MS;
            let cpu = sample.cpu_percent.map(f64::from);
            let memory = sample
                .memory_used_bytes
                .and_then(|value| i64::try_from(value).ok());
            let rx = sample
                .network
                .as_ref()
                .and_then(|value| i64::try_from(value.received_bytes_per_second).ok());
            let tx = sample
                .network
                .as_ref()
                .and_then(|value| i64::try_from(value.sent_bytes_per_second).ok());
            // The fullest disk, matching the rule `TrendSample` already
            // projects from a sample. `used`/`total` are read from the same
            // disk together and gated on one column pair: reporting a used
            // fraction against a different minute's total would misstate the
            // ratio the chart draws.
            let disk = sample.worst_disk().and_then(|disk| {
                let used = i64::try_from(disk.used_bytes).ok()?;
                let total = i64::try_from(disk.total_bytes).ok()?;
                Some((used, total))
            });
            let disk_used = disk.map(|(used, _)| used);
            let disk_total = disk.map(|(_, total)| total);
            let temp = sample
                .temperature
                .as_ref()
                .map(|temperature| f64::from(temperature.celsius));
            // Used and total are gated on one column pair for the same reason
            // as disk: a used fraction averaged against a different minute's
            // total would misstate the ratio. A machine with swap disabled
            // reports a real `Some(0)` total and is aggregated like any other
            // reading — the viewer, not the store, decides that a zero-capacity
            // device has no percentage to show.
            let swap = sample
                .swap_used_bytes
                .zip(sample.swap_total_bytes)
                .and_then(|(used, total)| {
                    Some((i64::try_from(used).ok()?, i64::try_from(total).ok()?))
                });
            let swap_used = swap.map(|(used, _)| used);
            let swap_total = swap.map(|(_, total)| total);
            let json = serde_json::to_string(sample)?;

            transaction.execute(
                "
                INSERT INTO minute_metrics(
                    minute_ms, sample_count, cpu_count, cpu_sum,
                    memory_used_count, memory_used_sum, rx_count, rx_sum,
                    tx_count, tx_sum, disk_count, disk_used_sum, disk_total_sum,
                    temp_count, temp_sum, swap_count, swap_used_sum, swap_total_sum,
                    last_sample_json
                ) VALUES (
                    ?1, 1, CASE WHEN ?2 IS NULL THEN 0 ELSE 1 END, ?2,
                    CASE WHEN ?3 IS NULL THEN 0 ELSE 1 END, ?3,
                    CASE WHEN ?4 IS NULL THEN 0 ELSE 1 END, ?4,
                    CASE WHEN ?5 IS NULL THEN 0 ELSE 1 END, ?5,
                    CASE WHEN ?6 IS NULL THEN 0 ELSE 1 END, ?6, ?7,
                    CASE WHEN ?8 IS NULL THEN 0 ELSE 1 END, ?8,
                    CASE WHEN ?9 IS NULL THEN 0 ELSE 1 END, ?9, ?10, ?11
                )
                ON CONFLICT(minute_ms) DO UPDATE SET
                    sample_count = sample_count + 1,
                    cpu_count = cpu_count + excluded.cpu_count,
                    cpu_sum = COALESCE(cpu_sum, 0) + COALESCE(excluded.cpu_sum, 0),
                    memory_used_count = memory_used_count + excluded.memory_used_count,
                    memory_used_sum = COALESCE(memory_used_sum, 0) + COALESCE(excluded.memory_used_sum, 0),
                    rx_count = rx_count + excluded.rx_count,
                    rx_sum = COALESCE(rx_sum, 0) + COALESCE(excluded.rx_sum, 0),
                    tx_count = tx_count + excluded.tx_count,
                    tx_sum = COALESCE(tx_sum, 0) + COALESCE(excluded.tx_sum, 0),
                    disk_count = disk_count + excluded.disk_count,
                    disk_used_sum = COALESCE(disk_used_sum, 0) + COALESCE(excluded.disk_used_sum, 0),
                    disk_total_sum = COALESCE(disk_total_sum, 0) + COALESCE(excluded.disk_total_sum, 0),
                    temp_count = temp_count + excluded.temp_count,
                    temp_sum = COALESCE(temp_sum, 0) + COALESCE(excluded.temp_sum, 0),
                    swap_count = swap_count + excluded.swap_count,
                    swap_used_sum = COALESCE(swap_used_sum, 0) + COALESCE(excluded.swap_used_sum, 0),
                    swap_total_sum = COALESCE(swap_total_sum, 0) + COALESCE(excluded.swap_total_sum, 0),
                    last_sample_json = excluded.last_sample_json
                ",
                params![
                    minute_ms, cpu, memory, rx, tx, disk_used, disk_total, temp, swap_used,
                    swap_total, json
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Query without an explicit page size.
    ///
    /// Still bounded: the previous `usize::MAX` form compiled to `LIMIT
    /// i64::MAX`, so a single request could materialise the whole store in one
    /// `Vec` and one IPC line. [`MAX_QUERY_ROWS`] is what retention can
    /// actually hold, so no legitimate range loses a row.
    pub fn query(
        &self,
        from_ms: i64,
        to_ms: i64,
        resolution: HistoryResolution,
    ) -> Result<Vec<MetricSample>, StoreError> {
        self.query_page(from_ms, to_ms, resolution, MAX_QUERY_ROWS)
    }

    pub fn query_page(
        &self,
        from_ms: i64,
        to_ms: i64,
        resolution: HistoryResolution,
        limit: usize,
    ) -> Result<Vec<MetricSample>, StoreError> {
        match resolution {
            HistoryResolution::Raw => self.query_raw(from_ms, to_ms, limit),
            HistoryResolution::Minute => self.query_minute(from_ms, to_ms, limit),
        }
    }

    fn query_raw(
        &self,
        from_ms: i64,
        to_ms: i64,
        limit: usize,
    ) -> Result<Vec<MetricSample>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT sample_json FROM metric_samples
             WHERE timestamp_ms BETWEEN ?1 AND ?2 ORDER BY timestamp_ms LIMIT ?3",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = statement.query_map(params![from_ms, to_ms, limit], |row| {
            row.get::<_, String>(0)
        })?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    fn query_minute(
        &self,
        from_ms: i64,
        to_ms: i64,
        limit: usize,
    ) -> Result<Vec<MetricSample>, StoreError> {
        let mut statement = self.connection.prepare(
            "
            SELECT minute_ms, cpu_count, cpu_sum, memory_used_count, memory_used_sum,
                   rx_count, rx_sum, tx_count, tx_sum,
                   disk_count, disk_used_sum, disk_total_sum, temp_count, temp_sum,
                   swap_count, swap_used_sum, swap_total_sum,
                   last_sample_json
            FROM minute_metrics
            WHERE minute_ms BETWEEN ?1 AND ?2 ORDER BY minute_ms LIMIT ?3
            ",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = statement.query_map(params![from_ms, to_ms, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<f64>>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, i64>(12)?,
                row.get::<_, Option<f64>>(13)?,
                row.get::<_, i64>(14)?,
                row.get::<_, Option<i64>>(15)?,
                row.get::<_, Option<i64>>(16)?,
                row.get::<_, String>(17)?,
            ))
        })?;

        rows.map(|row| {
            let (
                timestamp_ms,
                cpu_count,
                cpu,
                memory_count,
                memory,
                rx_count,
                rx,
                tx_count,
                tx,
                disk_count,
                disk_used,
                disk_total,
                temp_count,
                temp,
                swap_count,
                swap_used,
                swap_total,
                json,
            ) = row?;
            let mut sample: MetricSample = serde_json::from_str(&json)?;
            sample.timestamp_ms = timestamp_ms;
            sample.cpu_percent = average_f64(cpu, cpu_count).map(f64_to_f32);
            sample.memory_used_bytes = average_i64(memory, memory_count);
            if rx_count > 0 || tx_count > 0 {
                sample.network = Some(NetworkMetric {
                    received_bytes_per_second: average_i64(rx, rx_count).unwrap_or_default(),
                    sent_bytes_per_second: average_i64(tx, tx_count).unwrap_or_default(),
                });
            } else {
                sample.network = None;
            }
            // The averaged fullest-disk reading is not any single mount, so it
            // is carried as one synthetic entry rather than a real mount name
            // — history readers key off the value, not the label.
            sample.disks = if disk_count > 0 {
                vec![DiskMetric {
                    mount: String::from("(minute average)"),
                    used_bytes: average_i64(disk_used, disk_count).unwrap_or_default(),
                    total_bytes: average_i64(disk_total, disk_count).unwrap_or_default(),
                }]
            } else {
                Vec::new()
            };
            // Read from the minute aggregate, never left at whatever the last
            // sample of the minute happened to hold: a bucket written before
            // swap was aggregated has `swap_count == 0` and must report an
            // absent reading rather than a stale spot value dressed as a
            // minute average.
            sample.swap_used_bytes = average_i64(swap_used, swap_count);
            sample.swap_total_bytes = average_i64(swap_total, swap_count);
            sample.temperature = average_f64(temp, temp_count).map(|celsius| TemperatureMetric {
                label: String::from("(minute average)"),
                celsius: f64_to_f32(celsius),
                critical_celsius: None,
                sensor_count: 0,
            });
            Ok(sample)
        })
        .collect()
    }

    /// Delete history outside the retention window.
    ///
    /// `now_ms` must come from a monotonic source (see [`crate::Clock`]).
    /// Passing raw wall-clock time let a forward NTP step or a restored VM
    /// snapshot delete the entire history in one call, silently and
    /// irreversibly.
    pub fn prune(&mut self, now_ms: i64) -> Result<(), StoreError> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "DELETE FROM metric_samples WHERE timestamp_ms < ?1",
            [now_ms - RAW_RETENTION_MS],
        )?;
        transaction.execute(
            "DELETE FROM minute_metrics WHERE minute_ms < ?1",
            [now_ms - MINUTE_RETENTION_MS],
        )?;
        transaction.commit()?;
        self.enforce_size_cap_bytes(self.size_cap_bytes)
    }

    fn enforce_size_cap_bytes(&mut self, size_cap_bytes: i64) -> Result<(), StoreError> {
        let mut deleted_any = false;
        while self.database_live_size_bytes()? > size_cap_bytes {
            // Raw history is the denser resolution, so it is reclaimed first
            // and the longer-lived minute history only once raw rows run out.
            // Termination depends on this batch making progress: a round that
            // deletes nothing from either table cannot delete anything on the
            // next one either, so it must stop rather than spin.
            let mut deleted = self.connection.execute(
                "
                DELETE FROM metric_samples WHERE timestamp_ms IN (
                    SELECT timestamp_ms FROM metric_samples ORDER BY timestamp_ms LIMIT 1000
                )
                ",
                [],
            )?;
            if deleted == 0 {
                deleted = self.connection.execute(
                    "
                    DELETE FROM minute_metrics WHERE minute_ms IN (
                        SELECT minute_ms FROM minute_metrics ORDER BY minute_ms LIMIT 1000
                    )
                    ",
                    [],
                )?;
            }
            if deleted == 0 {
                break;
            }
            deleted_any = true;
        }
        if deleted_any || self.database_allocated_size_bytes()? > size_cap_bytes {
            // Row deletion alone leaves freelist pages behind, so the physical
            // 64 MiB contract requires a checkpoint and compaction.
            self.connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        }
        Ok(())
    }

    fn database_allocated_size_bytes(&self) -> Result<i64, StoreError> {
        let page_count: i64 = self
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = self
            .connection
            .query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(page_count.saturating_mul(page_size))
    }

    fn database_live_size_bytes(&self) -> Result<i64, StoreError> {
        let allocated = self.database_allocated_size_bytes()?;
        let free_pages: i64 = self
            .connection
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let page_size: i64 = self
            .connection
            .query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(allocated.saturating_sub(free_pages.saturating_mul(page_size)))
    }

    pub fn latest(&self) -> Result<Option<MetricSample>, StoreError> {
        let json = self
            .connection
            .query_row(
                "SELECT sample_json FROM metric_samples ORDER BY timestamp_ms DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(StoreError::from))
            .transpose()
    }
}

/// Add the later aggregate columns (disk, temperature, swap) to a
/// `minute_metrics` table created before they existed.
///
/// `CREATE TABLE IF NOT EXISTS` only runs the full DDL for a brand-new file,
/// so a store opened against an older on-disk schema would otherwise never
/// gain these columns. `SQLite` has no `ADD COLUMN IF NOT EXISTS`, so
/// presence is checked via `PRAGMA table_info` first; a table that already
/// has a column (the common case, once every store has been migrated once)
/// is left untouched.
fn migrate_minute_metrics_columns(connection: &Connection) -> Result<(), StoreError> {
    const REQUIRED_COLUMNS: [(&str, &str); 8] = [
        ("disk_count", "INTEGER NOT NULL DEFAULT 0"),
        ("disk_used_sum", "INTEGER"),
        ("disk_total_sum", "INTEGER"),
        ("temp_count", "INTEGER NOT NULL DEFAULT 0"),
        ("temp_sum", "REAL"),
        ("swap_count", "INTEGER NOT NULL DEFAULT 0"),
        ("swap_used_sum", "INTEGER"),
        ("swap_total_sum", "INTEGER"),
    ];

    let mut statement = connection.prepare("PRAGMA table_info(minute_metrics)")?;
    let existing: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;
    drop(statement);

    for (name, definition) in REQUIRED_COLUMNS {
        if !existing.iter().any(|column| column == name) {
            connection.execute_batch(&format!(
                "ALTER TABLE minute_metrics ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    Ok(())
}

// CPU samples are bounded percentages, so the f64 SQLite aggregate is always
// representable at the precision used by the f32 wire/domain field.
#[allow(clippy::cast_possible_truncation)]
fn f64_to_f32(value: f64) -> f32 {
    value as f32
}

fn average_f64(sum: Option<f64>, count: i64) -> Option<f64> {
    let count = u32::try_from(count).ok()?;
    (count > 0)
        .then(|| sum.map(|value| value / f64::from(count)))
        .flatten()
}

fn average_i64(sum: Option<i64>, count: i64) -> Option<u64> {
    (count > 0)
        .then(|| sum.and_then(|value| u64::try_from(value / count).ok()))
        .flatten()
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use crate::{
        CapabilityState, CollectorError, DiskMetric, HistoryResolution, MetricSample, MetricStore,
        NetworkMetric, TemperatureMetric,
    };

    use super::{
        MAX_QUERY_ROWS, MINUTE_MS, MINUTE_RETENTION_MS, RAW_RETENTION_MS, SAMPLE_INTERVAL_MS,
        SIZE_CAP_BYTES,
    };

    #[test]
    fn retention_constants_match_the_published_contract() {
        // README and docs promise 24-hour raw history, 7-day minute history and
        // a 64 MiB cap. These are the only place those numbers are expressed as
        // code, so a mistyped factor would silently change a user-facing
        // guarantee that nothing else checks.
        assert_eq!(RAW_RETENTION_MS, 86_400_000, "24 hours in milliseconds");
        assert_eq!(MINUTE_RETENTION_MS, 604_800_000, "7 days in milliseconds");
        assert_eq!(MINUTE_MS, 60_000, "one minute in milliseconds");
        assert_eq!(SIZE_CAP_BYTES, 67_108_864, "64 MiB in bytes");
        assert_eq!(SAMPLE_INTERVAL_MS, 2_000, "two-second live sampling");
        assert_eq!(MAX_QUERY_ROWS, 43_200, "24 hours of two-second samples");
        assert_eq!(MINUTE_RETENTION_MS, RAW_RETENTION_MS * 7);
    }

    fn sample(timestamp_ms: i64, cpu: f32) -> MetricSample {
        MetricSample {
            timestamp_ms,
            sequence: u64::try_from(timestamp_ms).unwrap_or_default(),
            cpu_percent: Some(cpu),
            memory_used_bytes: Some(100),
            memory_total_bytes: Some(200),
            swap_used_bytes: Some(0),
            swap_total_bytes: Some(0),
            disks: Vec::new(),
            network: Some(NetworkMetric {
                received_bytes_per_second: 10,
                sent_bytes_per_second: 20,
            }),
            temperature: None,
            uptime_seconds: 1,
            errors: Vec::new(),
        }
    }

    /// Samples padded with a collector error so a few hundred rows occupy
    /// enough pages for the size-cap paths to be observable at unit scale.
    fn bulky_samples(indices: std::ops::Range<i64>, step_ms: i64) -> Vec<MetricSample> {
        indices
            .map(|index| {
                let mut metric = sample(index * step_ms, 20.0);
                metric.errors.push(CollectorError {
                    source: String::from("test"),
                    kind: CapabilityState::Unsupported,
                    message: "x".repeat(1_024),
                });
                metric
            })
            .collect()
    }

    #[test]
    fn persists_raw_and_minute_history() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[sample(1_000, 10.0), sample(2_000, 30.0)])
            .unwrap_or_else(|error| panic!("{error}"));

        let raw = store
            .query(0, 10_000, HistoryResolution::Raw)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(raw.len(), 2);

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute.len(), 1);
        assert_eq!(minute[0].cpu_percent, Some(20.0));
    }

    #[test]
    fn a_repeated_timestamp_does_not_overwrite_history_or_double_count_the_minute() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let first = sample(1_000, 10.0);
        let repeat = sample(1_000, 90.0);

        store
            .insert_batch(&[first])
            .unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[repeat])
            .unwrap_or_else(|error| panic!("{error}"));

        let raw = store
            .query(0, 10_000, HistoryResolution::Raw)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(raw.len(), 1);
        assert_eq!(
            raw[0].cpu_percent,
            Some(10.0),
            "the persisted sample must not be replaced"
        );

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute.len(), 1);
        assert_eq!(
            minute[0].cpu_percent,
            Some(10.0),
            "the discarded duplicate must not enter the minute average"
        );
    }

    #[test]
    fn prunes_raw_before_minute_history() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let now = 8 * 24 * 60 * 60 * 1_000;
        store
            .insert_batch(&[sample(0, 10.0), sample(now, 20.0)])
            .unwrap_or_else(|error| panic!("{error}"));
        store.prune(now).unwrap_or_else(|error| panic!("{error}"));

        let raw = store
            .query(0, now, HistoryResolution::Raw)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].timestamp_ms, now);
    }

    #[test]
    fn minute_history_does_not_average_missing_metrics_as_zero() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let mut missing = sample(2_000, 0.0);
        missing.cpu_percent = None;
        missing.memory_used_bytes = None;
        missing.network = None;
        store
            .insert_batch(&[sample(1_000, 20.0), missing])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute[0].cpu_percent, Some(20.0));
        assert_eq!(minute[0].memory_used_bytes, Some(100));
        assert_eq!(
            minute[0]
                .network
                .as_ref()
                .map(|network| network.received_bytes_per_second),
            Some(10)
        );
    }

    #[test]
    fn query_page_bounds_history_allocation() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[
                sample(1_000, 10.0),
                sample(2_000, 20.0),
                sample(3_000, 30.0),
            ])
            .unwrap_or_else(|error| panic!("{error}"));

        let page = store
            .query_page(0, 10_000, HistoryResolution::Raw, 2)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(page.len(), 2);
        assert_eq!(page[1].timestamp_ms, 2_000);
    }

    #[test]
    fn samples_are_bucketed_by_the_minute_they_fall_in() {
        // The bucket key is the minute floor in milliseconds. Any other
        // arithmetic still produces one row per minute, so only querying by an
        // exact minute boundary distinguishes a correct key from a plausible one.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[
                sample(61_000, 10.0),
                sample(119_999, 30.0),
                sample(120_000, 50.0),
            ])
            .unwrap_or_else(|error| panic!("{error}"));

        let first = store
            .query(60_000, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(first.len(), 1, "both samples belong to the minute at 60000");
        assert_eq!(first[0].timestamp_ms, 60_000);
        assert_eq!(first[0].cpu_percent, Some(20.0));

        let second = store
            .query(120_000, 120_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(second.len(), 1, "the next minute is a separate bucket");
        assert_eq!(second[0].cpu_percent, Some(50.0));
    }

    #[test]
    fn minute_history_averages_rather_than_sums() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let mut low = sample(1_000, 10.0);
        low.memory_used_bytes = Some(100);
        let mut high = sample(2_000, 30.0);
        high.memory_used_bytes = Some(300);
        high.network = Some(NetworkMetric {
            received_bytes_per_second: 30,
            sent_bytes_per_second: 60,
        });
        store
            .insert_batch(&[low, high])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute[0].cpu_percent, Some(20.0), "(10 + 30) / 2");
        assert_eq!(minute[0].memory_used_bytes, Some(200), "(100 + 300) / 2");
        let network = minute[0]
            .network
            .as_ref()
            .unwrap_or_else(|| panic!("both samples carried a network reading"));
        assert_eq!(network.received_bytes_per_second, 20, "(10 + 30) / 2");
        assert_eq!(network.sent_bytes_per_second, 40, "(20 + 60) / 2");
    }

    #[test]
    fn minute_history_averages_the_fullest_disk_and_the_hottest_sensor() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let mut low = sample(1_000, 10.0);
        low.disks = vec![
            DiskMetric {
                mount: String::from("/"),
                total_bytes: 100,
                used_bytes: 20,
            },
            // The fullest disk wins per sample, matching `TrendSample`'s rule —
            // averaging every mount instead would blend an idle disk into the
            // one an operator actually needs to watch.
            DiskMetric {
                mount: String::from("/data"),
                total_bytes: 200,
                used_bytes: 100,
            },
        ];
        low.temperature = Some(TemperatureMetric {
            label: String::from("Package id 0"),
            celsius: 40.0,
            critical_celsius: None,
            sensor_count: 1,
        });
        let mut high = sample(2_000, 30.0);
        high.disks = vec![DiskMetric {
            mount: String::from("/"),
            total_bytes: 100,
            used_bytes: 60,
        }];
        high.temperature = Some(TemperatureMetric {
            label: String::from("Package id 0"),
            celsius: 60.0,
            critical_celsius: None,
            sensor_count: 1,
        });
        store
            .insert_batch(&[low, high])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        let disk = minute[0]
            .worst_disk()
            .unwrap_or_else(|| panic!("both samples carried a disk reading"));
        assert_eq!(
            disk.used_bytes, 80,
            "(100 + 60) / 2, the fullest disk each sample"
        );
        assert_eq!(disk.total_bytes, 150, "(200 + 100) / 2");
        assert_eq!(
            minute[0]
                .temperature
                .as_ref()
                .map(|temperature| temperature.celsius),
            Some(50.0),
            "(40 + 60) / 2"
        );
    }

    #[test]
    fn a_minute_without_any_disk_or_temperature_reading_reports_neither() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[sample(1_000, 10.0)])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            minute[0].disks.is_empty(),
            "no sample carried a disk reading"
        );
        assert!(minute[0].temperature.is_none());
    }

    #[test]
    fn a_store_opened_against_a_pre_disk_temp_schema_still_reads_and_writes() {
        // A file left over from before disk/temperature aggregation exists
        // only has the earlier columns. `MetricStore::open` must migrate it in
        // place rather than fail or silently drop the older rows.
        let directory = std::env::temp_dir().join(format!(
            "rackio-storage-migration-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap_or_else(|error| panic!("{error}"));
        let path = directory.join("metrics.sqlite3");
        {
            let connection = Connection::open(&path).unwrap_or_else(|error| panic!("{error}"));
            connection
                .execute_batch(
                    "
                    CREATE TABLE minute_metrics (
                        minute_ms INTEGER PRIMARY KEY,
                        sample_count INTEGER NOT NULL,
                        cpu_count INTEGER NOT NULL,
                        cpu_sum REAL,
                        memory_used_count INTEGER NOT NULL,
                        memory_used_sum INTEGER,
                        rx_count INTEGER NOT NULL,
                        rx_sum INTEGER,
                        tx_count INTEGER NOT NULL,
                        tx_sum INTEGER,
                        last_sample_json TEXT NOT NULL
                    );
                    INSERT INTO minute_metrics(
                        minute_ms, sample_count, cpu_count, cpu_sum,
                        memory_used_count, memory_used_sum, rx_count, rx_sum,
                        tx_count, tx_sum, last_sample_json
                    ) VALUES (
                        0, 1, 1, 10.0, 1, 100, 1, 10, 1, 20,
                        '{\"timestamp_ms\":0,\"sequence\":0,\"cpu_percent\":10.0,
                          \"memory_used_bytes\":100,\"memory_total_bytes\":200,
                          \"swap_used_bytes\":0,\"swap_total_bytes\":0,\"disks\":[],
                          \"network\":{\"received_bytes_per_second\":10,\"sent_bytes_per_second\":20},
                          \"uptime_seconds\":1,\"errors\":[]}'
                    );
                    ",
                )
                .unwrap_or_else(|error| panic!("{error}"));
        }

        let mut store = MetricStore::open(&path).unwrap_or_else(|error| panic!("{error}"));
        let pre_existing = store
            .query(0, 0, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(pre_existing.len(), 1, "the pre-migration row survives");
        assert_eq!(pre_existing[0].cpu_percent, Some(10.0));
        assert!(
            pre_existing[0].disks.is_empty(),
            "a minute captured before this schema change has no disk average"
        );
        assert!(pre_existing[0].temperature.is_none());
        assert_eq!(
            (
                pre_existing[0].swap_used_bytes,
                pre_existing[0].swap_total_bytes
            ),
            (None, None),
            "a minute captured before swap aggregation reports no swap rather \
             than the last sample's spot reading dressed as a minute average"
        );

        let mut with_disk = sample(120_000, 50.0);
        with_disk.disks = vec![DiskMetric {
            mount: String::from("/"),
            total_bytes: 100,
            used_bytes: 25,
        }];
        store
            .insert_batch(&[with_disk])
            .unwrap_or_else(|error| panic!("{error}"));
        let after_migration = store
            .query(120_000, 120_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            after_migration[0].worst_disk().map(|disk| disk.used_bytes),
            Some(25),
            "the migrated store aggregates disk readings written after it opened"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn minute_history_averages_swap_and_keeps_an_unread_minute_absent() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let mut first = sample(1_000, 10.0);
        first.swap_used_bytes = Some(1_000);
        first.swap_total_bytes = Some(4_000);
        let mut second = sample(3_000, 10.0);
        second.swap_used_bytes = Some(3_000);
        second.swap_total_bytes = Some(4_000);
        // A minute in which swap was never readable must stay absent: a zero
        // would read as a machine with idle swap rather than an unknown one.
        let mut unread = sample(120_000, 10.0);
        unread.swap_used_bytes = None;
        unread.swap_total_bytes = None;

        store
            .insert_batch(&[first, second, unread])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 180_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute[0].swap_used_bytes, Some(2_000));
        assert_eq!(minute[0].swap_total_bytes, Some(4_000));
        assert_eq!(
            (minute[1].swap_used_bytes, minute[1].swap_total_bytes),
            (None, None)
        );
    }

    #[test]
    fn minute_history_keeps_a_swapless_machine_at_a_real_zero_capacity() {
        // Swap disabled is a reading, not a gap: the store carries the zero
        // total through so the viewer can say "no swap device". Dropping it to
        // `None` here would make a swapless machine indistinguishable from one
        // whose swap could not be read at all.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[sample(1_000, 10.0)])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute[0].swap_used_bytes, Some(0));
        assert_eq!(minute[0].swap_total_bytes, Some(0));
    }

    #[test]
    fn a_minute_without_any_network_reading_reports_no_network() {
        // Reporting 0 B/s here would present an unreadable source as an idle
        // one, which is the same rule the collector enforces at sample time.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let mut without_network = sample(1_000, 10.0);
        without_network.network = None;
        store
            .insert_batch(&[without_network])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(minute[0].network.is_none());
    }

    #[test]
    fn a_minute_with_only_one_readable_direction_still_reports_network() {
        // A rate too large for the signed SQLite column is dropped on the way
        // in, leaving one direction counted and the other not. Either direction
        // surviving alone must still produce a reading rather than lose both.
        for (received, sent, expected_received, expected_sent) in
            [(u64::MAX, 40, 0, 40), (40, u64::MAX, 40, 0)]
        {
            let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
            let mut half_readable = sample(1_000, 10.0);
            half_readable.network = Some(NetworkMetric {
                received_bytes_per_second: received,
                sent_bytes_per_second: sent,
            });
            store
                .insert_batch(&[half_readable])
                .unwrap_or_else(|error| panic!("{error}"));

            let minute = store
                .query(0, 60_000, HistoryResolution::Minute)
                .unwrap_or_else(|error| panic!("{error}"));
            let network = minute[0]
                .network
                .as_ref()
                .unwrap_or_else(|| panic!("the readable direction must survive"));
            assert_eq!(network.received_bytes_per_second, expected_received);
            assert_eq!(network.sent_bytes_per_second, expected_sent);
        }
    }

    #[test]
    fn prune_keeps_each_resolution_for_its_own_retention_window() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let now = 30 * 24 * 60 * 60 * 1_000;
        // One sample just inside and one just outside each window, so a
        // cut-off computed by any other arithmetic lands on the wrong side.
        let raw_kept = now - RAW_RETENTION_MS + MINUTE_MS;
        let raw_dropped = now - RAW_RETENTION_MS - MINUTE_MS;
        let minute_kept = now - MINUTE_RETENTION_MS + MINUTE_MS;
        let minute_dropped = now - MINUTE_RETENTION_MS - MINUTE_MS;

        store
            .insert_batch(&[
                sample(minute_dropped, 10.0),
                sample(minute_kept, 20.0),
                sample(raw_dropped, 30.0),
                sample(raw_kept, 40.0),
            ])
            .unwrap_or_else(|error| panic!("{error}"));
        store.prune(now).unwrap_or_else(|error| panic!("{error}"));

        let raw = store
            .query(0, now, HistoryResolution::Raw)
            .unwrap_or_else(|error| panic!("{error}"));
        let raw_timestamps: Vec<_> = raw.iter().map(|entry| entry.timestamp_ms).collect();
        assert_eq!(
            raw_timestamps,
            vec![raw_kept],
            "raw history keeps exactly the last {RAW_RETENTION_MS} ms"
        );

        let minute = store
            .query(0, now, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        let minute_buckets: Vec<_> = minute.iter().map(|entry| entry.timestamp_ms).collect();
        let bucket = |timestamp_ms: i64| timestamp_ms.div_euclid(MINUTE_MS) * MINUTE_MS;
        assert_eq!(
            minute_buckets,
            vec![bucket(minute_kept), bucket(raw_dropped), bucket(raw_kept)],
            "minute history outlives raw history but not its own window"
        );
    }

    #[test]
    fn prune_does_not_compact_a_store_that_is_within_the_size_cap() {
        // Compaction is deliberately not unconditional: `VACUUM` rewrites the
        // whole file, so a routine prune of a small store must leave the
        // freelist pages in place for reuse rather than pay that cost.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&bulky_samples(0..500, 1_000))
            .unwrap_or_else(|error| panic!("{error}"));
        let before = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));

        // Far enough ahead that every sample falls outside both windows.
        store
            .prune(MINUTE_RETENTION_MS * 2)
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(
            store
                .query(0, i64::MAX, HistoryResolution::Raw)
                .unwrap_or_else(|error| panic!("{error}"))
                .is_empty(),
            "everything outside retention is deleted"
        );
        assert_eq!(
            store
                .database_allocated_size_bytes()
                .unwrap_or_else(|error| panic!("{error}")),
            before,
            "a store already under the cap is not rewritten"
        );
    }

    #[test]
    fn allocated_size_reports_real_page_usage() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let empty = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(empty > 0, "a schema-bearing database occupies pages");

        store
            .insert_batch(&bulky_samples(0..500, 1_000))
            .unwrap_or_else(|error| panic!("{error}"));

        let filled = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            filled > empty,
            "written rows must grow the reported size: {empty} -> {filled}"
        );
    }

    #[test]
    fn a_size_cap_that_cannot_be_met_stops_instead_of_looping() {
        // With every row deleted the database is still larger than an
        // unreachable cap. The loop has to recognise that neither delete made
        // progress and give up rather than spin.
        //
        // More than one delete batch of minute rows, so a loop that stops after
        // its first successful minute delete leaves history behind.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let samples: Vec<_> = (0..1_500)
            .map(|index| sample(index * MINUTE_MS, 20.0))
            .collect();
        store
            .insert_batch(&samples)
            .unwrap_or_else(|error| panic!("{error}"));

        store
            .enforce_size_cap_bytes(1)
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(
            store
                .query(0, i64::MAX, HistoryResolution::Raw)
                .unwrap_or_else(|error| panic!("{error}")),
            Vec::<MetricSample>::new()
        );
        assert!(
            store
                .query(0, i64::MAX, HistoryResolution::Minute)
                .unwrap_or_else(|error| panic!("{error}"))
                .is_empty(),
            "minute history is deleted once raw history runs out"
        );
    }

    #[test]
    fn a_cap_the_store_already_meets_deletes_nothing() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&[sample(1_000, 10.0), sample(2_000, 20.0)])
            .unwrap_or_else(|error| panic!("{error}"));

        store
            .enforce_size_cap_bytes(i64::MAX)
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(
            store
                .query(0, i64::MAX, HistoryResolution::Raw)
                .unwrap_or_else(|error| panic!("{error}"))
                .len(),
            2
        );
    }

    #[test]
    fn prune_enforces_the_size_cap_it_was_built_with() {
        // Retention deletion and the physical cap are separate obligations:
        // every sample here is inside both retention windows, so only the cap
        // can reclaim anything. Without this, `prune` could stop enforcing the
        // 64 MiB bound entirely and every other test would still pass.
        let mut store = MetricStore::in_memory()
            .unwrap_or_else(|error| panic!("{error}"))
            .with_size_cap_bytes(32 * 1_024);
        store
            .insert_batch(&bulky_samples(0..500, 1_000))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            store
                .database_allocated_size_bytes()
                .unwrap_or_else(|error| panic!("{error}"))
                > 32 * 1_024,
            "the store must exceed the injected cap before pruning"
        );

        store
            .prune(500_000)
            .unwrap_or_else(|error| panic!("{error}"));

        let allocated = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            allocated <= 32 * 1_024,
            "prune must bring the store back under its cap: {allocated} bytes"
        );
    }

    #[test]
    fn a_store_exactly_at_the_cap_is_left_alone() {
        // The cap is a maximum, not a threshold. Only a store whose live size
        // equals the cap exactly distinguishes `>` from `>=`, and deleting here
        // would discard history the contract promises to keep.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&bulky_samples(0..100, 1_000))
            .unwrap_or_else(|error| panic!("{error}"));
        let live = store
            .database_live_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));

        store
            .enforce_size_cap_bytes(live)
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(
            store
                .query(0, i64::MAX, HistoryResolution::Raw)
                .unwrap_or_else(|error| panic!("{error}"))
                .len(),
            100,
            "a store exactly at its cap keeps every sample"
        );
    }

    #[test]
    fn reclaiming_raw_history_alone_keeps_minute_history() {
        // Minute history is the cheaper, longer-lived resolution, so it is only
        // sacrificed once deleting raw rows can no longer make progress. All
        // 900 raw rows fit in one delete batch and their removal is enough, so
        // the minute rows must survive.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let samples = bulky_samples(0..900, 1_000);
        store
            .insert_batch(&samples)
            .unwrap_or_else(|error| panic!("{error}"));
        let live = store
            .database_live_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));

        store
            .enforce_size_cap_bytes(live / 2)
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(
            store
                .query(0, i64::MAX, HistoryResolution::Raw)
                .unwrap_or_else(|error| panic!("{error}"))
                .is_empty(),
            "the oldest raw batch is reclaimed first"
        );
        assert!(
            !store
                .query(0, i64::MAX, HistoryResolution::Minute)
                .unwrap_or_else(|error| panic!("{error}"))
                .is_empty(),
            "minute history survives while raw deletion still meets the cap"
        );
    }

    /// An emptied store whose freed pages are still allocated: its live size is
    /// far below its file size, which is the only state that separates the
    /// deletion loop from the compaction step.
    fn store_with_free_pages() -> MetricStore {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        store
            .insert_batch(&bulky_samples(0..500, 1_000))
            .unwrap_or_else(|error| panic!("{error}"));
        // Far enough ahead that retention empties both tables, and under the
        // default cap so this prune leaves the freelist pages in place.
        store
            .prune(MINUTE_RETENTION_MS * 2)
            .unwrap_or_else(|error| panic!("{error}"));
        let live = store
            .database_live_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        let allocated = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            live < allocated,
            "the emptied store must still hold freelist pages: {live} of {allocated}"
        );
        store
    }

    #[test]
    fn a_file_exactly_at_the_cap_is_not_rewritten() {
        // VACUUM rewrites the whole file, so it is owed only to a store that
        // actually exceeds its cap. A file exactly at the cap already satisfies
        // the contract and must not pay that cost.
        let mut store = store_with_free_pages();
        let allocated = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));

        store
            .enforce_size_cap_bytes(allocated)
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(
            store
                .database_allocated_size_bytes()
                .unwrap_or_else(|error| panic!("{error}")),
            allocated,
            "a file already within its cap keeps its free pages for reuse"
        );
    }

    #[test]
    fn an_oversized_file_is_compacted_even_when_nothing_is_deleted() {
        // Freed pages stay allocated until a VACUUM. A store whose live rows
        // already fit but whose file does not must still be compacted, or the
        // published cap would bound only logical rows and not the file on disk.
        let mut store = store_with_free_pages();
        let allocated = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        let live = store
            .database_live_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        let cap = live + (allocated - live) / 2;

        store
            .enforce_size_cap_bytes(cap)
            .unwrap_or_else(|error| panic!("{error}"));

        let compacted = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            compacted <= cap,
            "compaction must return the freed pages: {compacted} bytes against a {cap} byte cap"
        );
    }

    #[test]
    fn a_minute_whose_samples_all_lack_a_metric_reports_no_value() {
        // Aggregating two unreadable samples leaves a summed value of zero
        // beside a count of zero. Dividing by that count would report an
        // unreadable metric as 0, or crash the query, instead of omitting it.
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let unreadable = |timestamp_ms: i64| {
            let mut metric = sample(timestamp_ms, 0.0);
            metric.cpu_percent = None;
            metric.memory_used_bytes = None;
            metric.network = None;
            metric
        };
        store
            .insert_batch(&[unreadable(1_000), unreadable(2_000)])
            .unwrap_or_else(|error| panic!("{error}"));

        let minute = store
            .query(0, 60_000, HistoryResolution::Minute)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(minute.len(), 1, "the samples still form one bucket");
        assert_eq!(minute[0].cpu_percent, None);
        assert_eq!(minute[0].memory_used_bytes, None);
        assert!(minute[0].network.is_none());
    }

    #[test]
    fn latest_returns_the_newest_stored_sample() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        assert!(
            store
                .latest()
                .unwrap_or_else(|error| panic!("{error}"))
                .is_none(),
            "an empty store has no latest sample"
        );

        store
            .insert_batch(&[sample(2_000, 20.0), sample(1_000, 10.0)])
            .unwrap_or_else(|error| panic!("{error}"));

        let latest = store
            .latest()
            .unwrap_or_else(|error| panic!("{error}"))
            .unwrap_or_else(|| panic!("a stored sample must be returned"));
        assert_eq!(latest.timestamp_ms, 2_000);
        assert_eq!(latest.cpu_percent, Some(20.0));
    }

    #[test]
    fn size_cap_reclaims_sqlite_pages_after_deleting_oldest_history() {
        let mut store = MetricStore::in_memory().unwrap_or_else(|error| panic!("{error}"));
        let samples: Vec<_> = (0..500)
            .map(|timestamp_ms| {
                let mut metric = sample(timestamp_ms, 20.0);
                metric.errors.push(CollectorError {
                    source: String::from("test"),
                    kind: CapabilityState::Unsupported,
                    message: "x".repeat(1_024),
                });
                metric
            })
            .collect();
        store
            .insert_batch(&samples)
            .unwrap_or_else(|error| panic!("{error}"));

        store
            .enforce_size_cap_bytes(32 * 1_024)
            .unwrap_or_else(|error| panic!("{error}"));

        let allocated = store
            .database_allocated_size_bytes()
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(allocated <= 32 * 1_024, "allocated {allocated} bytes");
    }
}
