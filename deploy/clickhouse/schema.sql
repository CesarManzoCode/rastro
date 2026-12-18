-- rastro schema (contract §7.2). Idempotent: `scripts/env.py up` applies it on every start.

CREATE DATABASE IF NOT EXISTS rastro;

CREATE TABLE IF NOT EXISTS rastro.events (
  uuid UUID,
  status Enum8('ok' = 1, 'dead' = 2),
  dead_reason LowCardinality(String),
  timestamp DateTime64(3, 'UTC'),
  inserted_at DateTime64(3, 'UTC') DEFAULT now64(3),
  distinct_id String,
  issue_id UUID,
  fingerprint String,
  fingerprint_source LowCardinality(String),
  exception_types Array(String),
  exception_values Array(String),
  exception_list String,
  properties String,
  raw String,
  kafka_partition UInt16,
  kafka_offset UInt64
) ENGINE = MergeTree ORDER BY (issue_id, timestamp);

CREATE TABLE IF NOT EXISTS rastro.issues (
  issue_id UUID, fingerprint String, fingerprint_source LowCardinality(String),
  name String, description String, first_seen DateTime64(3, 'UTC'), version UInt64
) ENGINE = ReplacingMergeTree(version) ORDER BY issue_id;

CREATE TABLE IF NOT EXISTS rastro.alerts (
  issue_id UUID, bucket_start DateTime('UTC'), window_start DateTime('UTC'),
  count UInt32, baseline Float64, status LowCardinality(String),
  inserted_at DateTime64(3, 'UTC') DEFAULT now64(3)
) ENGINE = MergeTree ORDER BY (window_start, issue_id);

CREATE VIEW IF NOT EXISTS rastro.dead_letters AS
  SELECT uuid, dead_reason, raw, kafka_partition, kafka_offset, inserted_at
  FROM rastro.events WHERE status = 'dead';
