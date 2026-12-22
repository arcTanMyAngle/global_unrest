//! Parquet export and the versioned snapshot publish the API reads.

use std::path::PathBuf;

use chrono::Utc;
use duckdb::Connection;

use crate::types::{ExportReport, PublishReport, StorageError};

/// A filesystem path as a single-quoted DuckDB SQL string literal.
/// DuckDB accepts forward slashes on Windows; single quotes are doubled.
fn sql_path(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/").replace('\'', "''")
}

pub(crate) fn do_export_parquet(
    conn: &Connection,
    dir: PathBuf,
) -> Result<ExportReport, StorageError> {
    std::fs::create_dir_all(&dir)?;
    let count = |table: &str| -> Result<u64, StorageError> {
        let n: i64 = conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        Ok(n.max(0) as u64)
    };
    let report = ExportReport {
        events: count("events")?,
        buckets: count("region_buckets")?,
        baselines: count("baselines")?,
        dir: dir.clone(),
    };

    // Hive `date=YYYY-MM-DD` partitions; the derived date is UTC.
    // make_timestamp(µs) keeps this timezone-setting-independent.
    let sql = format!(
        "COPY (SELECT *, strftime(make_timestamp(ts_epoch_s * 1000000), '%Y-%m-%d') AS date
               FROM events)
         TO '{d}/events' (FORMAT PARQUET, PARTITION_BY (date));
         COPY (SELECT *, strftime(make_timestamp(bucket_start * 1000000), '%Y-%m-%d') AS date
               FROM region_buckets)
         TO '{d}/region_buckets' (FORMAT PARQUET, PARTITION_BY (date));
         COPY baselines TO '{d}/baselines.parquet' (FORMAT PARQUET);",
        d = sql_path(&dir)
    );
    conn.execute_batch(&sql)?;
    tracing::info!(dir = %dir.display(), events = report.events, "parquet export complete");
    Ok(report)
}

/// A small JSON sidecar in each snapshot directory — lets `services/api`
/// answer `/health` from disk alone, no DuckDB read needed.
#[derive(serde::Serialize)]
struct SnapshotManifest {
    version: String,
    published_at_epoch_s: i64,
    events: u64,
    buckets: u64,
    baselines: u64,
}

pub(crate) fn do_publish_snapshot(
    conn: &Connection,
    root: PathBuf,
    keep_last: Option<usize>,
) -> Result<PublishReport, StorageError> {
    std::fs::create_dir_all(&root)?;
    let published_at_epoch_s = Utc::now().timestamp();
    // Millis (not seconds) so two publishes in the same second still land in
    // distinct, lexicographically-sortable version directories; nudge past
    // the rare exact-millis collision (e.g. back-to-back test publishes).
    let mut millis = Utc::now().timestamp_millis();
    let mut version = format!("v{millis}");
    while root.join(&version).exists() {
        millis += 1;
        version = format!("v{millis}");
    }
    let version_dir = root.join(&version);

    let export = do_export_parquet(conn, version_dir.clone())?;
    let manifest = SnapshotManifest {
        version: version.clone(),
        published_at_epoch_s,
        events: export.events,
        buckets: export.buckets,
        baselines: export.baselines,
    };
    std::fs::write(
        version_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )?;

    // Atomic pointer flip: write-temp-then-rename replaces `LATEST` in one
    // filesystem op on both Windows and POSIX, so `services/api` never
    // observes a half-written pointer.
    let tmp = root.join(".LATEST.tmp");
    std::fs::write(&tmp, &version)?;
    std::fs::rename(&tmp, root.join("LATEST"))?;

    if let Some(keep) = keep_last {
        prune_old_snapshots(&root, &version, keep)?;
    }

    tracing::info!(version = %version, events = export.events, "snapshot published");
    Ok(PublishReport {
        version,
        dir: version_dir,
        events: export.events,
        buckets: export.buckets,
        baselines: export.baselines,
        published_at_epoch_s,
    })
}

/// Remove version directories under `root` beyond the newest `keep` (the
/// just-published `current` version always survives). Best-effort: a failed
/// removal is logged, not fatal — a stray old snapshot just costs disk.
fn prune_old_snapshots(
    root: &std::path::Path,
    current: &str,
    keep: usize,
) -> Result<(), StorageError> {
    let mut versions: Vec<String> = std::fs::read_dir(root)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with('v'))
        .collect();
    versions.sort_unstable();
    versions.reverse(); // newest first
    debug_assert_eq!(versions.first().map(String::as_str), Some(current));
    for stale in versions.into_iter().skip(keep.max(1)) {
        let path = root.join(&stale);
        if let Err(e) = std::fs::remove_dir_all(&path) {
            tracing::warn!(version = %stale, error = %e, "failed to prune old snapshot");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use chrono::TimeZone;
    use core_types::EventKind;

    #[test]
    fn parquet_export_is_date_partitioned_and_reimportable() {
        let store = open_mem();
        let mut day2 = sample_event(51, EventKind::Conflict, 3, 800);
        day2.ts_utc = Utc.with_ymd_and_hms(2026, 6, 2, 9, 0, 0).unwrap();
        let events = vec![
            sample_event(50, EventKind::NewsAttention, 1, 800),
            day2,
            sample_event(52, EventKind::Protest, 20, 900),
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("session");
        let report = store.export_parquet(out.clone()).wait().unwrap();
        assert_eq!(report.events, 3);
        assert!(report.buckets >= 3);
        assert_eq!(report.baselines, 8); // 2 cells × 4 time-of-day slots

        // Hive date partitioning on disk (the M4 handoff layout).
        let partitions: Vec<String> = std::fs::read_dir(out.join("events"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(partitions.contains(&"date=2026-06-01".to_string()));
        assert!(partitions.contains(&"date=2026-06-02".to_string()));

        // A fresh DuckDB can read everything back, scores included.
        let conn = Connection::open_in_memory().unwrap();
        let glob = |sub: &str| format!("{}/{sub}/**/*.parquet", sql_path(&out));
        let n: i64 = conn
            .query_row(
                &format!(
                    "SELECT count(*) FROM read_parquet('{}', hive_partitioning=1)",
                    glob("events")
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3);
        let (buckets, scored): (i64, i64) = conn
            .query_row(
                &format!(
                    "SELECT count(*), count(*) FILTER (WHERE combined_score > 0)
                     FROM read_parquet('{}', hive_partitioning=1)",
                    glob("region_buckets")
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(buckets as u64, report.buckets);
        assert_eq!(scored, buckets, "score columns must survive the roundtrip");
        let baselines: i64 = conn
            .query_row(
                &format!(
                    "SELECT count(*) FROM read_parquet('{}/baselines.parquet')",
                    sql_path(&out)
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(baselines, 8);
    }

    #[test]
    fn publish_snapshot_versions_latest_pointer_and_prunes() {
        let store = open_mem();
        store
            .ingest(vec![sample_event(60, EventKind::Protest, 1, 500)], vec![])
            .wait()
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("publish");

        let first = store
            .publish_snapshot(root.clone(), Some(2))
            .wait()
            .unwrap();
        assert_eq!(first.events, 1);
        assert!(root.join(&first.version).join("manifest.json").is_file());
        assert_eq!(
            std::fs::read_to_string(root.join("LATEST")).unwrap(),
            first.version
        );

        // A second publish repoints LATEST and both versions survive (keep_last=2).
        let second = store
            .publish_snapshot(root.clone(), Some(2))
            .wait()
            .unwrap();
        assert_ne!(first.version, second.version);
        assert_eq!(
            std::fs::read_to_string(root.join("LATEST")).unwrap(),
            second.version
        );
        assert!(root.join(&first.version).is_dir());

        // A third publish with keep_last=1 prunes everything but itself.
        let third = store
            .publish_snapshot(root.clone(), Some(1))
            .wait()
            .unwrap();
        assert!(!root.join(&first.version).exists());
        assert!(!root.join(&second.version).exists());
        assert!(root.join(&third.version).is_dir());

        // Re-readable via read_parquet, same as a plain export.
        let conn = Connection::open_in_memory().unwrap();
        let glob = format!(
            "{}/events/**/*.parquet",
            sql_path(&root.join(&third.version))
        );
        let n: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM read_parquet('{glob}', hive_partitioning=1)"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }
}
