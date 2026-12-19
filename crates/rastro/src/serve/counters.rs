//! Counting points of the consumer for the metrics of §7.8. The pipeline reports through
//! [`Recorder`]; the Prometheus exposition implements it. Row counters are reported only after
//! ClickHouse confirms the `INSERT` that wrote them.

/// Receiver of the pipeline's counts. Every method defaults to doing nothing.
pub trait Recorder: Send + Sync {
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
}

/// A recorder that drops every count.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopRecorder;

impl Recorder for NoopRecorder {}
