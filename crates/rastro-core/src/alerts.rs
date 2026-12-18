//! Alert cardinality limiter (contract §6, D06). Every spike fires exactly one alert. Alerts are
//! counted per window of `alerts.window_seconds` aligned to the Unix epoch: the first
//! `max_notifications_per_window - 1` alerts of a window go out as individual notifications and
//! every later alert of that window is `suppressed`; when the window closes, one digest
//! notification lists the issues of all its suppressed alerts. One slot is always kept for the
//! digest, so a window never has more than `max_notifications_per_window` notifications.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::spikes::{AlertsConfig, Spike};

/// What happened to an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertStatus {
    /// Sent as an individual notification.
    Emitted,
    /// Held back and listed in the digest of its window.
    Suppressed,
}

/// The alert of one spike, recorded whatever its status.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alert {
    pub issue_id: String,
    /// Start of the spiking bucket, in Unix seconds.
    pub bucket_start: i64,
    /// Start of the alert window, in Unix seconds.
    pub window_start: i64,
    pub status: AlertStatus,
}

/// A notification: one emitted alert, or the digest of the suppressed alerts of a window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notification {
    pub window_start: i64,
    pub issue_ids: Vec<String>,
    pub digest: bool,
}

#[derive(Debug, Default)]
struct Window {
    alerts: u32,
    suppressed: Vec<String>,
}

/// Turns spikes into alerts and notifications under the per-window cap.
#[derive(Debug)]
pub struct Limiter {
    window_seconds: i64,
    individual_limit: u32,
    /// Windows with at least one alert that have not closed yet, by start.
    open: BTreeMap<i64, Window>,
}

impl Limiter {
    /// A limiter for a validated configuration (`window_seconds > 0`, cap at least 1).
    pub fn new(config: &AlertsConfig) -> Self {
        Self {
            window_seconds: config.window_seconds as i64,
            individual_limit: config.max_notifications_per_window.saturating_sub(1),
            open: BTreeMap::new(),
        }
    }

    /// Start of the window that contains `at_secs`.
    pub fn window_of(&self, at_secs: i64) -> i64 {
        at_secs.div_euclid(self.window_seconds) * self.window_seconds
    }

    /// Fires the alert of `spike`, detected at `at_secs` (Unix seconds), and its individual
    /// notification when the window still has room for one.
    pub fn record(&mut self, spike: &Spike, at_secs: i64) -> (Alert, Option<Notification>) {
        let window_start = self.window_of(at_secs);
        let individual_limit = self.individual_limit;
        let window = self.open.entry(window_start).or_default();
        window.alerts += 1;
        let (status, notification) = if window.alerts <= individual_limit {
            let notification = Notification {
                window_start,
                issue_ids: vec![spike.issue_id.clone()],
                digest: false,
            };
            (AlertStatus::Emitted, Some(notification))
        } else {
            if !window.suppressed.contains(&spike.issue_id) {
                window.suppressed.push(spike.issue_id.clone());
            }
            (AlertStatus::Suppressed, None)
        };
        let alert = Alert {
            issue_id: spike.issue_id.clone(),
            bucket_start: spike.bucket_start,
            window_start,
            status,
        };
        (alert, notification)
    }

    /// Closes every window that ends at or before `ts_ms` (Unix milliseconds) and returns their
    /// digests, oldest first.
    pub fn advance_to(&mut self, ts_ms: i64) -> Vec<Notification> {
        let mut digests = Vec::new();
        while let Some(entry) = self.open.first_entry() {
            let end_ms = (*entry.key() + self.window_seconds).saturating_mul(1000);
            if end_ms > ts_ms {
                break;
            }
            let (start, window) = entry.remove_entry();
            digests.extend(digest(start, window));
        }
        digests
    }

    /// Closes every open window (end of input) and returns their digests, oldest first.
    pub fn finish(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.open)
            .into_iter()
            .filter_map(|(start, window)| digest(start, window))
            .collect()
    }
}

fn digest(window_start: i64, window: Window) -> Option<Notification> {
    (!window.suppressed.is_empty()).then_some(Notification {
        window_start,
        issue_ids: window.suppressed,
        digest: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter(max: u32) -> Limiter {
        Limiter::new(&AlertsConfig {
            window_seconds: 300,
            max_notifications_per_window: max,
        })
    }

    fn spike(issue: &str, bucket_start: i64) -> Spike {
        Spike {
            issue_id: issue.to_owned(),
            bucket_start,
            count: 50,
            baseline: 1.0,
        }
    }

    #[test]
    fn first_alerts_are_emitted_individually() {
        let mut limiter = limiter(10);
        let (alert, note) = limiter.record(&spike("a", 0), 300);
        assert_eq!(alert.status, AlertStatus::Emitted);
        assert_eq!(alert.window_start, 300);
        assert_eq!(
            note,
            Some(Notification {
                window_start: 300,
                issue_ids: vec!["a".to_owned()],
                digest: false
            })
        );
        assert!(limiter.advance_to(599_999).is_empty());
        assert!(limiter.advance_to(600_000).is_empty());
        assert!(limiter.finish().is_empty());
    }

    #[test]
    fn tenth_alert_of_a_window_is_suppressed_and_digested() {
        let mut limiter = limiter(10);
        let mut notes = Vec::new();
        let mut statuses = Vec::new();
        for i in 0..10 {
            let (alert, note) = limiter.record(&spike(&format!("i{i}"), 0), 300);
            statuses.push(alert.status);
            notes.extend(note);
        }
        assert_eq!(notes.len(), 9);
        assert_eq!(statuses[9], AlertStatus::Suppressed);
        let digests = limiter.advance_to(600_000);
        assert_eq!(
            digests,
            vec![Notification {
                window_start: 300,
                issue_ids: vec!["i9".to_owned()],
                digest: true
            }]
        );
    }

    #[test]
    fn windows_are_counted_separately() {
        let mut limiter = limiter(2);
        assert_eq!(
            limiter.record(&spike("a", 0), 300).0.status,
            AlertStatus::Emitted
        );
        assert_eq!(
            limiter.record(&spike("b", 0), 300).0.status,
            AlertStatus::Suppressed
        );
        assert_eq!(
            limiter.record(&spike("c", 300), 600).0.status,
            AlertStatus::Emitted
        );
        let digests = limiter.finish();
        assert_eq!(digests.len(), 1);
        assert_eq!(digests[0].window_start, 300);
        assert_eq!(digests[0].issue_ids, vec!["b".to_owned()]);
    }

    #[test]
    fn a_cap_of_one_only_sends_digests() {
        let mut limiter = limiter(1);
        let (alert, note) = limiter.record(&spike("a", 0), 300);
        assert_eq!(alert.status, AlertStatus::Suppressed);
        assert!(note.is_none());
        assert_eq!(limiter.finish()[0].issue_ids, vec!["a".to_owned()]);
    }
}
