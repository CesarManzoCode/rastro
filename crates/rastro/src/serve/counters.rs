//! Counting points of the pipeline for the metrics of §7.8. The HTTP capture and the consumer
//! report through [`Recorder`]; the Prometheus exposition ([`super::metrics::Metrics`])
//! implements it. Row counters are reported only after ClickHouse confirms the `INSERT` that
//! wrote them.

use rastro_core::symbolication::CacheStats;

/// Receiver of the pipeline's counts. Every method defaults to doing nothing.
pub trait Recorder: Send + Sync {
    /// Events of HTTP bodies whose every event Kafka acknowledged
    /// (`rastro_events_received_total{source="http"}`).
    fn events_received(&self, _count: u64) {}

    /// Messages read from Kafka (`rastro_events_consumed_total`).
    fn events_consumed(&self, _count: u64) {}

    /// `ok` rows confirmed by ClickHouse (`rastro_events_written_total`).
    fn rows_written(&self, _count: u64) {}

    /// `dead` rows confirmed by ClickHouse, by reason (`rastro_events_dead_total{reason}`).
    fn rows_dead(&self, _reason: &str, _count: u64) {}

    /// Resolved frames of confirmed `ok` rows by language (`javascript`, `java`, `unknown`) and
    /// outcome (`resolved` or the `resolve_failure`) (`rastro_frames_total{lang,outcome}`).
    fn frames(&self, _lang: &str, _outcome: &str, _count: u64) {}

    /// Issue rows written for fingerprints new to this process (`rastro_issues_created_total`).
    fn issues_created(&self, _count: u64) {}

    /// Spikes detected (`rastro_spikes_total`).
    fn spikes(&self, _count: u64) {}

    /// Alerts written to `rastro.alerts`, by status (`rastro_alerts_total{status}`).
    fn alerts(&self, _status: &str, _count: u64) {}

    /// Messages of `partition` in Kafka not yet written (`rastro_consumer_lag{partition}`).
    fn consumer_lag(&self, _partition: u16, _lag: u64) {}

    /// Duration of one confirmed `INSERT` into `rastro.events` (`rastro_insert_seconds`).
    fn insert_seconds(&self, _seconds: f64) {}

    /// Confirmation time minus `$rastro_sent_at` of one `ok` row
    /// (`rastro_event_latency_seconds`).
    fn event_latency_seconds(&self, _seconds: f64) {}

    /// Current counters and size of the symbol cache (`rastro_symbol_cache_hits_total`,
    /// `rastro_symbol_cache_misses_total`, `rastro_symbol_cache_bytes`). The counters in `stats`
    /// are totals since the store was created.
    fn symbol_cache(&self, _stats: CacheStats) {}
}

/// A recorder that drops every count.
#[cfg(test)]
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopRecorder;

#[cfg(test)]
impl Recorder for NoopRecorder {}
