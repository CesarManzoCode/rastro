//! Configuration of `rastro serve` from `RASTRO_*` environment variables (contract §7.6).

use std::path::PathBuf;

use anyhow::{Context, bail};

/// Settings of `rastro serve`.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub kafka_brokers: String,
    pub kafka_topic: String,
    pub clickhouse_url: String,
    pub clickhouse_user: String,
    pub clickhouse_password: String,
    pub symbol_dir: PathBuf,
    pub symbol_cache_bytes: u64,
    pub rules_path: PathBuf,
    pub spikes_config: PathBuf,
    pub notify_path: PathBuf,
    #[allow(dead_code, reason = "read by the HTTP capture server")]
    pub http_addr: String,
    #[allow(dead_code, reason = "read by the metrics server")]
    pub metrics_addr: String,
}

/// Default of `RASTRO_KAFKA_TOPIC`.
pub const DEFAULT_TOPIC: &str = "exceptions";
/// Default of `RASTRO_HTTP_ADDR`.
pub const DEFAULT_HTTP_ADDR: &str = "0.0.0.0:13010";
/// Default of `RASTRO_METRICS_ADDR`.
pub const DEFAULT_METRICS_ADDR: &str = "0.0.0.0:13011";
/// Default of `RASTRO_CLICKHOUSE_USER` and `RASTRO_CLICKHOUSE_PASSWORD` (§7.2).
pub const DEFAULT_CLICKHOUSE_CREDENTIAL: &str = "rastro";

impl Config {
    /// Reads the process environment.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| match std::env::var(key) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(error).with_context(|| format!("reading {key}")),
        })
    }

    /// Reads the settings through `lookup`, which returns `None` for an unset variable. Brokers,
    /// ClickHouse URL and every path are required; the rest have the defaults of §7.2 and §7.6,
    /// and the symbol cache the 1 GiB of D07.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> anyhow::Result<Option<String>>,
    ) -> anyhow::Result<Self> {
        let optional = |key: &str| -> anyhow::Result<Option<String>> {
            Ok(lookup(key)?.filter(|value| !value.trim().is_empty()))
        };
        let required = |key: &str| -> anyhow::Result<String> {
            match optional(key)? {
                Some(value) => Ok(value),
                None => bail!("{key} must be set"),
            }
        };
        let or_default = |key: &str, default: &str| -> anyhow::Result<String> {
            Ok(optional(key)?.unwrap_or_else(|| default.to_owned()))
        };
        let symbol_cache_bytes = match optional("RASTRO_SYMBOL_CACHE_BYTES")? {
            Some(value) => crate::parse_cache_bytes(&value)?,
            None => rastro_core::symbolication::DEFAULT_CACHE_BYTES,
        };
        Ok(Config {
            kafka_brokers: required("RASTRO_KAFKA_BROKERS")?,
            kafka_topic: or_default("RASTRO_KAFKA_TOPIC", DEFAULT_TOPIC)?,
            clickhouse_url: required("RASTRO_CLICKHOUSE_URL")?,
            clickhouse_user: or_default("RASTRO_CLICKHOUSE_USER", DEFAULT_CLICKHOUSE_CREDENTIAL)?,
            clickhouse_password: or_default(
                "RASTRO_CLICKHOUSE_PASSWORD",
                DEFAULT_CLICKHOUSE_CREDENTIAL,
            )?,
            symbol_dir: required("RASTRO_SYMBOL_DIR")?.into(),
            symbol_cache_bytes,
            rules_path: required("RASTRO_RULES_PATH")?.into(),
            spikes_config: required("RASTRO_SPIKES_CONFIG")?.into(),
            notify_path: required("RASTRO_NOTIFY_PATH")?.into(),
            http_addr: or_default("RASTRO_HTTP_ADDR", DEFAULT_HTTP_ADDR)?,
            metrics_addr: or_default("RASTRO_METRICS_ADDR", DEFAULT_METRICS_ADDR)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> anyhow::Result<Option<String>> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| Ok(pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
    }

    const REQUIRED: [(&str, &str); 6] = [
        ("RASTRO_KAFKA_BROKERS", "127.0.0.1:9092"),
        ("RASTRO_CLICKHOUSE_URL", "http://127.0.0.1:8123"),
        ("RASTRO_SYMBOL_DIR", "/symbols"),
        ("RASTRO_RULES_PATH", "/rules.json"),
        ("RASTRO_SPIKES_CONFIG", "/spikes.json"),
        ("RASTRO_NOTIFY_PATH", "/notify.jsonl"),
    ];

    #[test]
    fn defaults_fill_the_optional_variables() {
        let config = Config::from_lookup(lookup(&REQUIRED)).unwrap();
        assert_eq!(config.kafka_topic, "exceptions");
        assert_eq!(config.clickhouse_user, "rastro");
        assert_eq!(config.clickhouse_password, "rastro");
        assert_eq!(config.http_addr, "0.0.0.0:13010");
        assert_eq!(config.metrics_addr, "0.0.0.0:13011");
        assert_eq!(config.symbol_cache_bytes, 1 << 30);
        assert_eq!(config.notify_path, PathBuf::from("/notify.jsonl"));
    }

    #[test]
    fn required_variables_and_cache_bytes_are_checked() {
        let mut pairs = REQUIRED.to_vec();
        pairs.push(("RASTRO_SYMBOL_CACHE_BYTES", "0"));
        pairs.push(("RASTRO_KAFKA_TOPIC", "t"));
        let config = Config::from_lookup(lookup(&pairs)).unwrap();
        assert_eq!(
            (config.symbol_cache_bytes, config.kafka_topic.as_str()),
            (0, "t")
        );

        let missing = Config::from_lookup(lookup(&REQUIRED[1..])).unwrap_err();
        assert!(
            missing.to_string().contains("RASTRO_KAFKA_BROKERS"),
            "{missing}"
        );

        let mut bad = REQUIRED.to_vec();
        bad.push(("RASTRO_SYMBOL_CACHE_BYTES", "1 GiB"));
        assert!(Config::from_lookup(lookup(&bad)).is_err());
    }
}
