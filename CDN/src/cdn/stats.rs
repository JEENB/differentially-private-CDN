//! CSV stats writer + `/internal/stats/<origin>` JSON serialiser.
//! Both are lightweight wrappers around [`CacheStatistics`] that are
//! only run at cache-touch time, so we don't mind holding a mutex
//! briefly on the shared `BufWriter`.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use crate::cdn::cache::CacheStatistics;
use crate::cdn::origin_cache::OriginCache;
use crate::config::OriginMode;
use crate::logger::Logger;

pub struct StatsCsvWriter {
    pub node_name: String,
    writer: Mutex<BufWriter<std::fs::File>>,
}

impl StatsCsvWriter {
    pub fn new(path: &str, node_name: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let write_header = std::path::Path::new(path)
            .metadata()
            .map(|metadata| metadata.len() == 0)
            .unwrap_or(true);
        let mut writer = BufWriter::new(file);
        if write_header {
            writeln!(
                writer,
                "node_name,origin_name,requests,hits,misses,evictions,expired_entries,hit_rate_percent,total_cache_get_ms,total_miss_fetch_put_ms"
            )?;
            writer.flush()?;
        }
        Ok(Self {
            node_name: node_name.to_string(),
            writer: Mutex::new(writer),
        })
    }

    pub fn write_row(
        &self,
        origin_name: &str,
        stats: &CacheStatistics,
        total_get_time: Duration,
        total_miss_time: Duration,
    ) {
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writeln!(
                writer,
                "{},{},{},{},{},{},{},{:.2},{:.3},{:.3}",
                self.node_name,
                origin_name,
                stats.total_requests,
                stats.hits,
                stats.misses,
                stats.evictions,
                stats.expired_entries,
                stats.hit_rate(),
                total_get_time.as_secs_f64() * 1000.0,
                total_miss_time.as_secs_f64() * 1000.0
            );
            let _ = writer.flush();
        }
    }
}

pub fn log_cache_stats(
    origin_cache: &OriginCache,
    node_name: &str,
    logger: &Logger,
    total_get_time: Duration,
    total_miss_time: Duration,
    stats_writer: &StatsCsvWriter,
) {
    let stats = origin_cache.cache.get_stats();

    logger.log_debug(&format!(
        "[STATS][{}] Origin '{}': requests={}, hits={}, misses={}, evictions={}, expired_entries={}, hit_rate={:.2}%, total_cache_get={:.3} ms, total_miss_fetch_put={:.3} ms",
        node_name,
        origin_cache.config.name,
        stats.total_requests,
        stats.hits,
        stats.misses,
        stats.evictions,
        stats.expired_entries,
        stats.hit_rate(),
        total_get_time.as_secs_f64() * 1000.0,
        total_miss_time.as_secs_f64() * 1000.0
    ));
    stats_writer.write_row(
        &origin_cache.config.name,
        &stats,
        total_get_time,
        total_miss_time,
    );
}

fn merged_hit_rate(total_requests: usize, hits: usize) -> f64 {
    if total_requests == 0 {
        0.0
    } else {
        (hits as f64 / total_requests as f64) * 100.0
    }
}

pub fn cache_stats_json(origin_cache: &OriginCache, node_name: &str) -> String {
    let stats = origin_cache.cache.get_stats();
    let pir_ok = origin_cache.pir_query_successes.load(Ordering::Relaxed) as usize;
    let miss_term = origin_cache.encrypted_miss_terminal.load(Ordering::Relaxed) as usize;
    let (disp_req, disp_hit, disp_miss, hit_rate) = if matches!(
        origin_cache.config.mode,
        OriginMode::PirFull | OriginMode::PirSubset
    ) {
        let total_req = stats.total_requests + pir_ok + miss_term;
        let total_hit = stats.hits + pir_ok;
        let total_miss = stats.misses + miss_term;
        (
            total_req,
            total_hit,
            total_miss,
            merged_hit_rate(total_req, total_hit),
        )
    } else {
        (
            stats.total_requests,
            stats.hits,
            stats.misses,
            stats.hit_rate(),
        )
    };
    let resident_entries = origin_cache.cache.snapshot_entries().len();
    let metadata_version = origin_cache.metadata_version.load(Ordering::Relaxed);
    let promotion_stats = if let Some(ref tracker) = origin_cache.promotion_tracker {
        let states = tracker.by_child.lock().unwrap();
        let child_json = states
            .iter()
            .map(|(child_name, state)| {
                format!(
                    "\"{}\":{{\"cumulative_requests\":{},\"window_requests\":{},\"cumulative_reports\":{},\"window_reports\":{}}}",
                    child_name,
                    state.cumulative_requests,
                    state.window_requests,
                    state.cumulative_estimator.report_count(),
                    state.window_estimator.report_count(),
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            ",\"metadata_version\":{},\"promotion_stats\":{{{}}}",
            metadata_version, child_json
        )
    } else {
        format!(",\"metadata_version\":{}", metadata_version)
    };
    let promotion_and_eviction_stats = format!(
        ",\"promotion_mode\":\"{}\",\"promotion_batches_sent\":{},\"promotion_batches_received\":{},\"promotion_items_sent\":{},\"promotion_items_received\":{},\"eviction_batches_sent\":{},\"eviction_batches_received\":{},\"eviction_items_spilled_to_origin\":{}",
        origin_cache.config.pir_promotion_mode.as_str(),
        origin_cache.promotion_batches_sent.load(Ordering::Relaxed),
        origin_cache
            .promotion_batches_received
            .load(Ordering::Relaxed),
        origin_cache.promotion_items_sent.load(Ordering::Relaxed),
        origin_cache.promotion_items_received.load(Ordering::Relaxed),
        origin_cache.eviction_batches_sent.load(Ordering::Relaxed),
        origin_cache.eviction_batches_received.load(Ordering::Relaxed),
        origin_cache.eviction_items_spilled_to_origin.load(Ordering::Relaxed),
    );
    format!(
        "{{\"node_name\":\"{}\",\"origin\":\"{}\",\"requests\":{},\"hits\":{},\"misses\":{},\"evictions\":{},\"expired_entries\":{},\"hit_rate_percent\":{:.2},\"resident_entries\":{}{}{}}}",
        node_name,
        origin_cache.config.name,
        disp_req,
        disp_hit,
        disp_miss,
        stats.evictions,
        stats.expired_entries,
        hit_rate,
        resident_entries,
        promotion_stats,
        promotion_and_eviction_stats
    )
}
