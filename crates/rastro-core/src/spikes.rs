//! Per-issue spike detection (contract §6, D05) and the stream API that joins it with the alert
//! limiter of [`crate::alerts`].
//!
//! Buckets of `bucket_seconds` are aligned to the Unix epoch. The open bucket closes when an
//! event (or an [`Detector::advance_to`]) of a later bucket arrives, or at [`Detector::finish`],
//! and each issue counted in it is evaluated then. The baseline of an issue is its mean count over
//! the `baseline_buckets` bucket slots before the evaluated one, where a slot with project events
//! but none of the issue counts as 0, and slots before the first event of the issue or without any
//! project event are left out. With fewer than `min_history_buckets` slots left, the baseline is
//! the mean, over the other issues that do have that history, of their own baseline; 0 if there
//! are none. A bucket spikes when `count >= min_threshold` and `count > multiplier × baseline`,
//! and a spike silences its issue for `snooze_minutes`: buckets that start before
//! `bucket_start + snooze` do not spike.
//!
//! The state is a pure function of the counts per (issue, bucket), so it can be rebuilt with
//! [`Detector::restore`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::alerts::{Alert, Limiter, Notification};

/// Spike detection and alert configuration (`fixtures/spikes/config.json`). Every key is
/// required: there are no built-in defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpikeConfig {
    pub bucket_seconds: u32,
    pub baseline_buckets: u32,
    pub min_history_buckets: u32,
    pub multiplier: f64,
    pub min_threshold: u64,
    pub snooze_minutes: u32,
    pub alerts: AlertsConfig,
}

/// The `alerts` object of [`SpikeConfig`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertsConfig {
    pub window_seconds: u32,
    pub max_notifications_per_window: u32,
}

/// Why a spike configuration cannot be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid spike configuration: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid spike configuration: {0}")]
    Invalid(&'static str),
}

impl SpikeConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let config: Self = serde_json::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.bucket_seconds == 0 {
            return Err(ConfigError::Invalid("`bucket_seconds` must be positive"));
        }
        if self.baseline_buckets == 0 {
            return Err(ConfigError::Invalid("`baseline_buckets` must be positive"));
        }
        if !self.multiplier.is_finite() || self.multiplier < 0.0 {
            return Err(ConfigError::Invalid(
                "`multiplier` must be a finite non-negative number",
            ));
        }
        if self.alerts.window_seconds == 0 {
            return Err(ConfigError::Invalid(
                "`alerts.window_seconds` must be positive",
            ));
        }
        if self.alerts.max_notifications_per_window == 0 {
            return Err(ConfigError::Invalid(
                "`alerts.max_notifications_per_window` must be at least 1",
            ));
        }
        Ok(())
    }
}

/// A spike of one issue in one bucket.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Spike {
    pub issue_id: String,
    /// Start of the bucket, in Unix seconds.
    pub bucket_start: i64,
    pub count: u64,
    pub baseline: f64,
}

/// A bucket that has just been closed and evaluated.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedBucket {
    /// Start of the bucket, in Unix seconds.
    pub bucket_start: i64,
    /// Nominal end of the bucket, in Unix seconds: the time of its spikes and alerts.
    pub closed_at: i64,
    /// Its spikes, by `issue_id`.
    pub spikes: Vec<Spike>,
}

#[derive(Debug)]
struct IssueState {
    first_bucket: i64,
    /// Counts of the closed buckets that can still enter a baseline.
    history: BTreeMap<i64, u64>,
    /// First bucket start that may spike again.
    snoozed_until: i64,
}

impl IssueState {
    fn new(first_bucket: i64) -> Self {
        Self {
            first_bucket,
            history: BTreeMap::new(),
            snoozed_until: i64::MIN,
        }
    }

    /// Number of baseline slots of the issue and its mean count over them.
    fn baseline(&self, slots: &[i64]) -> (usize, f64) {
        let mut n = 0usize;
        let mut sum = 0u64;
        for slot in slots.iter().filter(|&&slot| slot >= self.first_bucket) {
            n += 1;
            sum += self.history.get(slot).copied().unwrap_or(0);
        }
        let mean = if n == 0 { 0.0 } else { sum as f64 / n as f64 };
        (n, mean)
    }
}

/// The per-issue spike detector over a time-ordered stream of events.
#[derive(Debug)]
pub struct Detector {
    bucket_seconds: i64,
    baseline_buckets: i64,
    min_history_buckets: usize,
    multiplier: f64,
    min_threshold: u64,
    snooze_seconds: i64,
    /// Latest bucket reached by an event or by `advance_to`.
    clock_bucket: Option<i64>,
    /// The bucket being counted, if it has events.
    open: Option<i64>,
    open_counts: BTreeMap<String, u64>,
    /// Closed buckets with project events that can still enter a baseline.
    active: BTreeSet<i64>,
    issues: HashMap<String, IssueState>,
}

impl Detector {
    /// A detector for a validated configuration.
    pub fn new(config: &SpikeConfig) -> Self {
        Self {
            bucket_seconds: i64::from(config.bucket_seconds),
            baseline_buckets: i64::from(config.baseline_buckets),
            min_history_buckets: config.min_history_buckets as usize,
            multiplier: config.multiplier,
            min_threshold: config.min_threshold,
            snooze_seconds: i64::from(config.snooze_minutes) * 60,
            clock_bucket: None,
            open: None,
            open_counts: BTreeMap::new(),
            active: BTreeSet::new(),
            issues: HashMap::new(),
        }
    }

    /// Rebuilds the detector from counts per (issue, bucket start in Unix seconds) as of `now_ms`:
    /// buckets before the one of `now_ms` are replayed as closed (their spikes are discarded, but
    /// they set the snoozes) and the counts of later buckets go to the open bucket of `now_ms`.
    /// The result equals the detector that saw the events when the counts go back to the first
    /// event of every issue.
    pub fn restore(
        config: &SpikeConfig,
        counts: impl IntoIterator<Item = (String, i64, u64)>,
        now_ms: i64,
    ) -> Self {
        let mut detector = Self::new(config);
        let now_bucket = detector.bucket_of_ms(now_ms);
        let mut by_bucket: BTreeMap<i64, BTreeMap<String, u64>> = BTreeMap::new();
        for (issue_id, start, count) in counts {
            if count == 0 {
                continue;
            }
            let bucket = detector.align(start).min(now_bucket);
            *by_bucket
                .entry(bucket)
                .or_default()
                .entry(issue_id)
                .or_default() += count;
        }
        for (bucket, counts) in by_bucket {
            detector.clock_bucket = Some(bucket);
            detector.open = Some(bucket);
            for (issue_id, count) in counts {
                detector
                    .issues
                    .entry(issue_id.clone())
                    .or_insert_with(|| IssueState::new(bucket));
                detector.open_counts.insert(issue_id, count);
            }
            if bucket < now_bucket {
                detector.close();
            }
        }
        detector.clock_bucket = Some(now_bucket);
        detector
    }

    /// Start, in Unix seconds, of the bucket that contains `ts_ms`.
    pub fn bucket_of_ms(&self, ts_ms: i64) -> i64 {
        ts_ms.div_euclid(self.bucket_seconds * 1000) * self.bucket_seconds
    }

    fn align(&self, secs: i64) -> i64 {
        secs.div_euclid(self.bucket_seconds) * self.bucket_seconds
    }

    /// Counts one event of `issue_id` at `ts_ms` (Unix milliseconds), first closing the open
    /// bucket if `ts_ms` falls in a later one. An event older than the latest bucket reached is
    /// counted in that bucket.
    pub fn observe(&mut self, issue_id: &str, ts_ms: i64) -> Option<ClosedBucket> {
        let closed = self.advance_to(ts_ms);
        let bucket = self
            .clock_bucket
            .unwrap_or_else(|| self.bucket_of_ms(ts_ms));
        self.open = Some(bucket);
        self.issues
            .entry(issue_id.to_owned())
            .or_insert_with(|| IssueState::new(bucket));
        *self.open_counts.entry(issue_id.to_owned()).or_default() += 1;
        closed
    }

    /// Moves the clock to `ts_ms` (Unix milliseconds), closing and evaluating the open bucket if
    /// `ts_ms` falls in a later one.
    pub fn advance_to(&mut self, ts_ms: i64) -> Option<ClosedBucket> {
        let bucket = self.bucket_of_ms(ts_ms);
        let clock = self.clock_bucket.map_or(bucket, |clock| clock.max(bucket));
        self.clock_bucket = Some(clock);
        match self.open {
            Some(open) if clock > open => Some(self.close()),
            _ => None,
        }
    }

    /// Closes and evaluates the open bucket (end of input).
    pub fn finish(&mut self) -> Option<ClosedBucket> {
        self.open.is_some().then(|| self.close())
    }

    fn close(&mut self) -> ClosedBucket {
        let bucket = self.open.take().expect("close needs an open bucket");
        let counts = std::mem::take(&mut self.open_counts);
        let slots: Vec<i64> = self
            .active
            .range(bucket - self.baseline_buckets * self.bucket_seconds..bucket)
            .copied()
            .collect();

        let mut fallback = None;
        let mut spikes = Vec::new();
        for (issue_id, &count) in &counts {
            let state = &self.issues[issue_id];
            let (history, mean) = state.baseline(&slots);
            let baseline = if history >= self.min_history_buckets {
                mean
            } else {
                *fallback.get_or_insert_with(|| self.fallback_baseline(&slots))
            };
            if count >= self.min_threshold
                && count as f64 > self.multiplier * baseline
                && bucket >= state.snoozed_until
            {
                spikes.push(Spike {
                    issue_id: issue_id.clone(),
                    bucket_start: bucket,
                    count,
                    baseline,
                });
            }
        }

        for spike in &spikes {
            if let Some(state) = self.issues.get_mut(&spike.issue_id) {
                state.snoozed_until = bucket + self.snooze_seconds;
            }
        }
        // Only slots after `keep_from` can enter the baseline of a later bucket.
        let keep_from = bucket + self.bucket_seconds - self.baseline_buckets * self.bucket_seconds;
        self.active.insert(bucket);
        self.active = self.active.split_off(&keep_from);
        for (issue_id, count) in counts {
            if let Some(state) = self.issues.get_mut(&issue_id) {
                state.history.insert(bucket, count);
            }
        }
        for state in self.issues.values_mut() {
            if state
                .history
                .first_key_value()
                .is_some_and(|(&b, _)| b < keep_from)
            {
                state.history = state.history.split_off(&keep_from);
            }
        }

        ClosedBucket {
            bucket_start: bucket,
            closed_at: bucket + self.bucket_seconds,
            spikes,
        }
    }

    /// Mean of the baselines of the issues with enough history over `slots`; 0 if none.
    fn fallback_baseline(&self, slots: &[i64]) -> f64 {
        let (n, sum) = self
            .issues
            .values()
            .map(|state| state.baseline(slots))
            .filter(|&(history, _)| history >= self.min_history_buckets)
            .fold((0usize, 0.0), |(n, sum), (_, mean)| (n + 1, sum + mean));
        if n == 0 { 0.0 } else { sum / n as f64 }
    }
}

/// One output object of `rastro spikes` (§6).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Output {
    Spike(Spike),
    Alert(Alert),
    Notification(Notification),
}

/// Spike detector and alert limiter over one time-ordered stream: what the pipeline feeds.
/// Every call returns the spikes, alerts and notifications it produced, in time order; each spike
/// is followed by its alert and, when emitted, by its individual notification.
#[derive(Debug)]
pub struct Monitor {
    detector: Detector,
    limiter: Limiter,
}

impl Monitor {
    pub fn new(config: &SpikeConfig) -> Self {
        Self {
            detector: Detector::new(config),
            limiter: Limiter::new(&config.alerts),
        }
    }

    /// A monitor whose detector is rebuilt with [`Detector::restore`]. Its alert windows start
    /// empty.
    pub fn restore(
        config: &SpikeConfig,
        counts: impl IntoIterator<Item = (String, i64, u64)>,
        now_ms: i64,
    ) -> Self {
        Self {
            detector: Detector::restore(config, counts, now_ms),
            limiter: Limiter::new(&config.alerts),
        }
    }

    /// Counts one event of `issue_id` at `ts_ms` (Unix milliseconds).
    pub fn observe(&mut self, issue_id: &str, ts_ms: i64) -> Vec<Output> {
        let closed = self.detector.observe(issue_id, ts_ms);
        self.emit(closed, Some(ts_ms))
    }

    /// Moves the clock to `ts_ms` (Unix milliseconds) without an event.
    pub fn advance_to(&mut self, ts_ms: i64) -> Vec<Output> {
        let closed = self.detector.advance_to(ts_ms);
        self.emit(closed, Some(ts_ms))
    }

    /// Closes the open bucket and every alert window (end of input).
    pub fn finish(&mut self) -> Vec<Output> {
        let closed = self.detector.finish();
        self.emit(closed, None)
    }

    fn emit(&mut self, closed: Option<ClosedBucket>, now_ms: Option<i64>) -> Vec<Output> {
        let mut out = Vec::new();
        if let Some(closed) = closed {
            let digests = self.limiter.advance_to(closed.closed_at * 1000);
            out.extend(digests.into_iter().map(Output::Notification));
            for spike in closed.spikes {
                let (alert, notification) = self.limiter.record(&spike, closed.closed_at);
                out.push(Output::Spike(spike));
                out.push(Output::Alert(alert));
                out.extend(notification.map(Output::Notification));
            }
        }
        let digests = match now_ms {
            Some(ts_ms) => self.limiter.advance_to(ts_ms),
            None => self.limiter.finish(),
        };
        out.extend(digests.into_iter().map(Output::Notification));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::AlertStatus;

    const BUCKET_MS: i64 = 300_000;

    fn config() -> SpikeConfig {
        SpikeConfig::from_json(include_str!("../../../fixtures/spikes/config.json"))
            .expect("fixture config loads")
    }

    /// Events of a plan of `(bucket index, issue, count)`, in time order: the events of a bucket
    /// are spread one millisecond apart from its start.
    fn events(plan: &[(i64, &str, u64)]) -> Vec<(String, i64)> {
        let mut plan = plan.to_vec();
        plan.sort_by_key(|&(bucket, _, _)| bucket);
        let mut out = Vec::new();
        let mut offset = 0;
        let mut current = i64::MIN;
        for (bucket, issue, count) in plan {
            if bucket != current {
                current = bucket;
                offset = 0;
            }
            for _ in 0..count {
                out.push((issue.to_owned(), bucket * BUCKET_MS + offset));
                offset += 1;
            }
        }
        out
    }

    /// Plan of `count` events of `issue` in each bucket of `buckets`.
    fn steady(
        issue: &'static str,
        buckets: std::ops::Range<i64>,
        count: u64,
    ) -> Vec<(i64, &'static str, u64)> {
        buckets.map(|bucket| (bucket, issue, count)).collect()
    }

    fn run(plan: &[(i64, &str, u64)]) -> Vec<Output> {
        let mut monitor = Monitor::new(&config());
        let mut out = Vec::new();
        for (issue, ts_ms) in events(plan) {
            out.extend(monitor.observe(&issue, ts_ms));
        }
        out.extend(monitor.finish());
        out
    }

    fn spikes(out: &[Output]) -> Vec<Spike> {
        out.iter()
            .filter_map(|o| match o {
                Output::Spike(spike) => Some(spike.clone()),
                _ => None,
            })
            .collect()
    }

    fn keys(out: &[Output]) -> Vec<(String, i64)> {
        spikes(out)
            .into_iter()
            .map(|s| (s.issue_id, s.bucket_start))
            .collect()
    }

    #[test]
    fn config_requires_every_key() {
        let config = config();
        assert_eq!(config.bucket_seconds, 300);
        assert_eq!(config.baseline_buckets, 12);
        assert_eq!(config.min_history_buckets, 3);
        assert_eq!(config.multiplier, 3.0);
        assert_eq!(config.min_threshold, 20);
        assert_eq!(config.snooze_minutes, 60);
        assert_eq!(config.alerts.window_seconds, 300);
        assert_eq!(config.alerts.max_notifications_per_window, 10);

        let mut value = serde_json::to_value(&config).unwrap();
        value.as_object_mut().unwrap().remove("multiplier");
        assert!(SpikeConfig::from_json(&value.to_string()).is_err());
        let mut value = serde_json::to_value(&config).unwrap();
        value["extra"] = 1.into();
        assert!(SpikeConfig::from_json(&value.to_string()).is_err());
        let mut value = serde_json::to_value(&config).unwrap();
        value["alerts"]["max_notifications_per_window"] = 0.into();
        assert!(matches!(
            SpikeConfig::from_json(&value.to_string()),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn new_issue_without_other_issues_has_zero_baseline() {
        let out = run(&[(0, "new", 25)]);
        assert_eq!(
            spikes(&out),
            vec![Spike {
                issue_id: "new".to_owned(),
                bucket_start: 0,
                count: 25,
                baseline: 0.0
            }]
        );
    }

    #[test]
    fn new_issue_uses_the_mean_of_other_issues() {
        // `a` and `b` average 10 per bucket over the last hour: the fallback baseline is 10.
        let mut plan = steady("a", 0..13, 10);
        plan.extend(steady("b", 0..13, 10));
        plan.push((12, "quiet", 25));
        plan.push((12, "loud", 31));
        let out = run(&plan);
        let spikes = spikes(&out);
        assert_eq!(spikes.len(), 1);
        assert_eq!(spikes[0].issue_id, "loud");
        assert_eq!(spikes[0].bucket_start, 3600);
        assert_eq!(spikes[0].baseline, 10.0);
    }

    #[test]
    fn issue_with_short_history_falls_back() {
        // Two buckets of history are not enough: the baseline is the mean of `a` (10), not the
        // 30 of `young` itself.
        let mut plan = steady("a", 0..13, 10);
        plan.push((10, "young", 30));
        plan.push((11, "young", 30));
        plan.push((12, "young", 31));
        let out = run(&plan);
        assert_eq!(keys(&out), vec![("young".to_owned(), 3600)]);
        assert_eq!(spikes(&out)[0].baseline, 10.0);
    }

    #[test]
    fn ramp_fires_once_it_exceeds_three_times_the_baseline() {
        let mut plan = steady("r", 0..12, 10);
        plan.push((12, "r", 30)); // 30 is not > 3 × 10
        plan.push((13, "r", 40)); // baseline (11 × 10 + 30) / 12, 3× = 35
        let out = run(&plan);
        let spikes = spikes(&out);
        assert_eq!(spikes.len(), 1);
        assert_eq!(spikes[0].bucket_start, 13 * 300);
        assert!((spikes[0].baseline - 140.0 / 12.0).abs() < 1e-9);
    }

    #[test]
    fn burst_below_the_minimum_does_not_fire() {
        let mut plan = steady("low", 0..12, 1);
        plan.push((12, "low", 19));
        plan.push((12, "fresh", 19));
        assert!(spikes(&run(&plan)).is_empty());
    }

    #[test]
    fn buckets_without_project_events_are_excluded() {
        // Buckets 6..12 have no events at all: the baseline at 12 is 10, not 60 / 12 = 5.
        let mut plan = steady("g", 0..6, 10);
        plan.push((12, "g", 25));
        assert!(spikes(&run(&plan)).is_empty());

        let mut plan = steady("g", 0..6, 10);
        plan.push((12, "g", 31));
        let out = run(&plan);
        assert_eq!(keys(&out), vec![("g".to_owned(), 3600)]);
        assert_eq!(spikes(&out)[0].baseline, 10.0);
    }

    #[test]
    fn buckets_with_other_project_events_count_as_zero() {
        // `other` keeps buckets 6..12 active, so they count as 0 for `z`: baseline 60 / 12 = 5.
        let mut plan = steady("z", 0..6, 10);
        plan.extend(steady("other", 6..12, 1));
        plan.push((12, "z", 25));
        let out = run(&plan);
        assert_eq!(keys(&out), vec![("z".to_owned(), 3600)]);
        assert_eq!(spikes(&out)[0].baseline, 5.0);
    }

    #[test]
    fn repeated_spike_within_the_snooze_is_silenced() {
        let plan = [(0, "s", 25), (6, "s", 200), (11, "s", 500), (12, "s", 2000)];
        let out = run(&plan);
        assert_eq!(
            keys(&out),
            vec![("s".to_owned(), 0), ("s".to_owned(), 3600)]
        );
    }

    #[test]
    fn state_is_rebuilt_from_counts() {
        let mut plan = steady("a", 0..24, 10);
        plan.push((5, "b", 31));
        plan.push((10, "b", 40));
        plan.push((18, "b", 200));
        plan.extend(steady("c", 3..14, 5));
        plan.push((14, "c", 60));
        plan.push((20, "d", 60));
        let events = events(&plan);
        let split = events
            .iter()
            .position(|&(_, ts)| ts >= 10 * BUCKET_MS)
            .unwrap()
            + 3;

        let config = config();
        let mut original = Detector::new(&config);
        let mut counts: BTreeMap<(String, i64), u64> = BTreeMap::new();
        for (issue, ts_ms) in &events[..split] {
            original.observe(issue, *ts_ms);
            *counts
                .entry((issue.clone(), original.bucket_of_ms(*ts_ms)))
                .or_default() += 1;
        }
        let now_ms = events[split - 1].1;
        let mut restored = Detector::restore(
            &config,
            counts
                .into_iter()
                .map(|((issue, bucket), n)| (issue, bucket, n)),
            now_ms,
        );

        let mut from_original = Vec::new();
        let mut from_restored = Vec::new();
        for (issue, ts_ms) in &events[split..] {
            from_original.extend(original.observe(issue, *ts_ms));
            from_restored.extend(restored.observe(issue, *ts_ms));
        }
        from_original.extend(original.finish());
        from_restored.extend(restored.finish());
        assert_eq!(from_original, from_restored);
        let spikes: Vec<(String, i64)> = from_original
            .iter()
            .flat_map(|closed| &closed.spikes)
            .map(|s| (s.issue_id.clone(), s.bucket_start))
            .collect();
        // `b` at bucket 10 is snoozed by its spike at 5 and the restored detector knows it.
        assert_eq!(
            spikes,
            vec![
                ("c".to_owned(), 14 * 300),
                ("b".to_owned(), 18 * 300),
                ("d".to_owned(), 20 * 300)
            ]
        );
    }

    #[test]
    fn storm_of_150_spikes_in_one_window() {
        let issues: Vec<String> = (0..150).map(|i| format!("issue-{i:03}")).collect();
        let plan: Vec<(i64, &str, u64)> = issues.iter().map(|i| (0, i.as_str(), 25)).collect();
        let out = run(&plan);

        assert_eq!(spikes(&out).len(), 150);
        let alerts: Vec<&Alert> = out
            .iter()
            .filter_map(|o| match o {
                Output::Alert(alert) => Some(alert),
                _ => None,
            })
            .collect();
        assert_eq!(alerts.len(), 150);
        let emitted = alerts
            .iter()
            .filter(|a| a.status == AlertStatus::Emitted)
            .count();
        let suppressed: Vec<&str> = alerts
            .iter()
            .filter(|a| a.status == AlertStatus::Suppressed)
            .map(|a| a.issue_id.as_str())
            .collect();
        assert_eq!(emitted, 9);
        assert_eq!(suppressed.len(), 141);
        assert!(alerts.iter().all(|a| a.window_start == 300));

        let notifications: Vec<&Notification> = out
            .iter()
            .filter_map(|o| match o {
                Output::Notification(n) => Some(n),
                _ => None,
            })
            .collect();
        assert_eq!(notifications.len(), 10);
        let individual = notifications.iter().filter(|n| !n.digest).count();
        assert_eq!(individual, 9);
        let digest = notifications.iter().find(|n| n.digest).unwrap();
        assert_eq!(digest.window_start, 300);
        assert_eq!(digest.issue_ids, suppressed);
        assert!(matches!(out.last(), Some(Output::Notification(n)) if n.digest));
    }

    #[test]
    fn outputs_serialize_with_their_kind() {
        let out = run(&[(0, "new", 25)]);
        let lines: Vec<String> = out
            .iter()
            .map(|o| serde_json::to_string(o).unwrap())
            .collect();
        assert_eq!(
            lines,
            vec![
                r#"{"kind":"spike","issue_id":"new","bucket_start":0,"count":25,"baseline":0.0}"#,
                r#"{"kind":"alert","issue_id":"new","bucket_start":0,"window_start":300,"status":"emitted"}"#,
                r#"{"kind":"notification","window_start":300,"issue_ids":["new"],"digest":false}"#,
            ]
        );
    }
}
