//! Prometheus metrics of §7.8 and their `GET /metrics` exposition.
//!
//! Counters are registered without `_total`: `prometheus-client` appends it when it encodes them.
//! The registry is encoded in the OpenMetrics text format, which Prometheus scrapes natively.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::routing::get;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;
use rastro_core::event::DeadReason;
use rastro_core::symbolication::CacheStats;

use super::counters::Recorder;

/// Content type of the OpenMetrics text exposition.
pub const CONTENT_TYPE_OPENMETRICS: &str =
    "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// Bucket bounds of `rastro_insert_seconds`, in seconds.
const INSERT_BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];
/// Bucket bounds of `rastro_event_latency_seconds`, in seconds; 5 s is the p99 bound of D10.
const LATENCY_BUCKETS: [f64; 13] = [
    0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0,
];

/// Value of the `source` label of `rastro_events_received_total`.
pub const SOURCE_HTTP: &str = "http";

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct SourceLabels {
    source: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ReasonLabels {
    reason: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct FrameLabels {
    lang: String,
    outcome: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct StatusLabels {
    status: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct PartitionLabels {
    partition: u16,
}

/// Every series of §7.8 in one registry. Implements [`Recorder`].
#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    received: Family<SourceLabels, Counter>,
    consumed: Counter,
    written: Counter,
    dead: Family<ReasonLabels, Counter>,
    frames: Family<FrameLabels, Counter>,
    issues_created: Counter,
    spikes: Counter,
    alerts: Family<StatusLabels, Counter>,
    cache_hits: Counter,
    cache_misses: Counter,
    cache_bytes: Gauge,
    consumer_lag: Family<PartitionLabels, Gauge>,
    insert_seconds: Histogram,
    event_latency_seconds: Histogram,
    /// Totals of the symbol store already added to the cache counters.
    seen_hits: AtomicU64,
    seen_misses: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    /// A registry with every name and label of §7.8. The series with a fixed label value
    /// (`source="http"` and each dead reason) exist from the start, at 0.
    pub fn new() -> Self {
        let mut registry = Registry::default();
        let received = Family::<SourceLabels, Counter>::default();
        let consumed = Counter::default();
        let written = Counter::default();
        let dead = Family::<ReasonLabels, Counter>::default();
        let frames = Family::<FrameLabels, Counter>::default();
        let issues_created = Counter::default();
        let spikes = Counter::default();
        let alerts = Family::<StatusLabels, Counter>::default();
        let cache_hits = Counter::default();
        let cache_misses = Counter::default();
        let cache_bytes = Gauge::default();
        let consumer_lag = Family::<PartitionLabels, Gauge>::default();
        let insert_seconds = Histogram::new(INSERT_BUCKETS);
        let event_latency_seconds = Histogram::new(LATENCY_BUCKETS);

        registry.register(
            "rastro_events_received",
            "Events accepted by the HTTP capture after Kafka acknowledged them",
            received.clone(),
        );
        registry.register(
            "rastro_events_consumed",
            "Messages read from Kafka",
            consumed.clone(),
        );
        registry.register(
            "rastro_events_written",
            "ok rows confirmed by ClickHouse",
            written.clone(),
        );
        registry.register(
            "rastro_events_dead",
            "dead rows confirmed by ClickHouse, by reason",
            dead.clone(),
        );
        registry.register(
            "rastro_frames",
            "Resolved frames of confirmed ok rows, by language and outcome",
            frames.clone(),
        );
        registry.register(
            "rastro_issues_created",
            "Issue rows written for fingerprints new to this process",
            issues_created.clone(),
        );
        registry.register("rastro_spikes", "Spikes detected", spikes.clone());
        registry.register(
            "rastro_alerts",
            "Alerts written to rastro.alerts, by status",
            alerts.clone(),
        );
        registry.register(
            "rastro_symbol_cache_hits",
            "Symbol queries answered from the cache",
            cache_hits.clone(),
        );
        registry.register(
            "rastro_symbol_cache_misses",
            "Symbol queries that went to disk",
            cache_misses.clone(),
        );
        registry.register(
            "rastro_symbol_cache_bytes",
            "Estimated bytes of the parsed symbol sets in the cache",
            cache_bytes.clone(),
        );
        registry.register(
            "rastro_consumer_lag",
            "Messages of the partition in Kafka not yet written to ClickHouse",
            consumer_lag.clone(),
        );
        registry.register(
            "rastro_insert_seconds",
            "Duration of confirmed INSERTs into rastro.events",
            insert_seconds.clone(),
        );
        registry.register(
            "rastro_event_latency_seconds",
            "Insert confirmation time minus $rastro_sent_at of ok rows",
            event_latency_seconds.clone(),
        );

        // Created at zero so the series exist before the first event; the guard is dropped at once.
        drop(received.get_or_create(&SourceLabels {
            source: SOURCE_HTTP.to_owned(),
        }));
        for reason in [
            DeadReason::InvalidJson,
            DeadReason::InvalidSchema,
            DeadReason::Oversized,
            DeadReason::CorruptSymbolSet,
        ] {
            drop(dead.get_or_create(&ReasonLabels {
                reason: reason.as_str().to_owned(),
            }));
        }

        Self {
            registry,
            received,
            consumed,
            written,
            dead,
            frames,
            issues_created,
            spikes,
            alerts,
            cache_hits,
            cache_misses,
            cache_bytes,
            consumer_lag,
            insert_seconds,
            event_latency_seconds,
            seen_hits: AtomicU64::new(0),
            seen_misses: AtomicU64::new(0),
        }
    }

    /// The OpenMetrics text exposition of every series.
    pub fn render(&self) -> String {
        let mut text = String::new();
        // Writing into a `String` cannot fail.
        encode(&mut text, &self.registry).expect("encoding metrics into a String");
        text
    }
}

/// Adds to `counter` what the store total `total` grew since the largest total already seen.
/// Safe under concurrent calls with stale totals: only the growth past the maximum is added.
fn add_growth(counter: &Counter, seen: &AtomicU64, total: u64) {
    let previous = seen.fetch_max(total, Ordering::Relaxed);
    if total > previous {
        counter.inc_by(total - previous);
    }
}

impl Recorder for Metrics {
    fn events_received(&self, count: u64) {
        self.received
            .get_or_create(&SourceLabels {
                source: SOURCE_HTTP.to_owned(),
            })
            .inc_by(count);
    }

    fn events_consumed(&self, count: u64) {
        self.consumed.inc_by(count);
    }

    fn rows_written(&self, count: u64) {
        self.written.inc_by(count);
    }

    fn rows_dead(&self, reason: &str, count: u64) {
        self.dead
            .get_or_create(&ReasonLabels {
                reason: reason.to_owned(),
            })
            .inc_by(count);
    }

    fn frames(&self, lang: &str, outcome: &str, count: u64) {
        self.frames
            .get_or_create(&FrameLabels {
                lang: lang.to_owned(),
                outcome: outcome.to_owned(),
            })
            .inc_by(count);
    }

    fn issues_created(&self, count: u64) {
        self.issues_created.inc_by(count);
    }

    fn spikes(&self, count: u64) {
        self.spikes.inc_by(count);
    }

    fn alerts(&self, status: &str, count: u64) {
        self.alerts
            .get_or_create(&StatusLabels {
                status: status.to_owned(),
            })
            .inc_by(count);
    }

    fn consumer_lag(&self, partition: u16, lag: u64) {
        self.consumer_lag
            .get_or_create(&PartitionLabels { partition })
            .set(i64::try_from(lag).unwrap_or(i64::MAX));
    }

    fn insert_seconds(&self, seconds: f64) {
        self.insert_seconds.observe(seconds);
    }

    fn event_latency_seconds(&self, seconds: f64) {
        self.event_latency_seconds.observe(seconds);
    }

    fn symbol_cache(&self, stats: CacheStats) {
        add_growth(&self.cache_hits, &self.seen_hits, stats.hits);
        add_growth(&self.cache_misses, &self.seen_misses, stats.misses);
        self.cache_bytes
            .set(i64::try_from(stats.bytes).unwrap_or(i64::MAX));
    }
}

/// The router of `GET /metrics`.
pub fn router(metrics: Arc<Metrics>) -> Router {
    Router::new()
        .route("/metrics", get(scrape))
        .with_state(metrics)
}

async fn scrape(State(metrics): State<Arc<Metrics>>) -> impl IntoResponse {
    ([(CONTENT_TYPE, CONTENT_TYPE_OPENMETRICS)], metrics.render())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every sample name of §7.8, with the label sets the pipeline reports.
    const SERIES: [&str; 14] = [
        r#"rastro_events_received_total{source="http"} 3"#,
        "rastro_events_consumed_total 5",
        "rastro_events_written_total 4",
        r#"rastro_events_dead_total{reason="invalid_json"} 1"#,
        r#"rastro_frames_total{lang="javascript",outcome="resolved"} 7"#,
        "rastro_issues_created_total 2",
        "rastro_spikes_total 1",
        r#"rastro_alerts_total{status="emitted"} 1"#,
        "rastro_symbol_cache_hits_total 9",
        "rastro_symbol_cache_misses_total 2",
        "rastro_symbol_cache_bytes 4096",
        r#"rastro_consumer_lag{partition="11"} 42"#,
        "rastro_insert_seconds_count 1",
        "rastro_event_latency_seconds_count 1",
    ];

    #[test]
    fn render_exposes_every_series_of_the_contract() {
        let metrics = Metrics::new();
        metrics.events_received(3);
        metrics.events_consumed(5);
        metrics.rows_written(4);
        metrics.rows_dead("invalid_json", 1);
        metrics.frames("javascript", "resolved", 7);
        metrics.issues_created(2);
        metrics.spikes(1);
        metrics.alerts("emitted", 1);
        metrics.symbol_cache(CacheStats {
            hits: 9,
            misses: 2,
            bytes: 4096,
            entries: 1,
        });
        metrics.consumer_lag(11, 42);
        metrics.insert_seconds(0.2);
        metrics.event_latency_seconds(1.5);

        let text = metrics.render();
        for series in SERIES {
            assert!(
                text.lines().any(|line| line == series),
                "missing {series}:\n{text}"
            );
        }
        for histogram in ["rastro_insert_seconds", "rastro_event_latency_seconds"] {
            assert!(
                text.contains(&format!("# TYPE {histogram} histogram")),
                "{text}"
            );
            assert!(
                text.contains(&format!("{histogram}_bucket{{le=\"5.0\"}}")),
                "{text}"
            );
            assert!(text.contains(&format!("{histogram}_sum ")), "{text}");
        }
    }

    #[test]
    fn fixed_label_series_exist_before_any_count() {
        let text = Metrics::new().render();
        assert!(text.contains(r#"rastro_events_received_total{source="http"} 0"#));
        for reason in [
            "invalid_json",
            "invalid_schema",
            "oversized",
            "corrupt_symbol_set",
        ] {
            let line = format!("rastro_events_dead_total{{reason=\"{reason}\"}} 0");
            assert!(text.contains(&line), "missing {line}:\n{text}");
        }
        assert!(text.ends_with("# EOF\n"));
    }

    #[test]
    fn cache_counters_add_only_the_growth_of_the_store_totals() {
        let metrics = Metrics::new();
        let stats = |hits, misses| CacheStats {
            hits,
            misses,
            bytes: 0,
            entries: 0,
        };
        metrics.symbol_cache(stats(4, 1));
        metrics.symbol_cache(stats(10, 3));
        // A stale total from a concurrent caller adds nothing.
        metrics.symbol_cache(stats(6, 2));
        let text = metrics.render();
        assert!(
            text.contains("rastro_symbol_cache_hits_total 10\n"),
            "{text}"
        );
        assert!(
            text.contains("rastro_symbol_cache_misses_total 3\n"),
            "{text}"
        );
    }
}
