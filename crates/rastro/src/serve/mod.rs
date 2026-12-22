//! `rastro serve`: HTTP capture, Kafka consumer, batch processing, ClickHouse writes and
//! Prometheus metrics (contract §7.1–§7.8), all in one tokio runtime.
//!
//! Start-up order: wait until no `INSERT` of a previous process is still running, read
//! `max(kafka_offset)` per partition and the counts of the last hour from ClickHouse, rebuild the
//! spike detector, split one queue per partition of the topic and only then assign the partitions
//! at `max(kafka_offset)+1` (or the beginning). Then one task per partition loops: collect a batch,
//! process it in `spawn_blocking`, write the issues it opened, write its rows and only then read
//! the next batch. Kafka keeps no consumer offsets: ClickHouse is the only source of the resume
//! point (D03).

mod batch;
pub(crate) mod capture;
mod config;
mod counters;
mod metrics;
mod process;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::num::NonZero;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use clickhouse::Client;
use rastro_core::grouping::Rules;
use rastro_core::spikes::{Monitor, Output, SpikeConfig};
use rastro_core::symbolication::SymbolStore;
use rdkafka::consumer::stream_consumer::StreamPartitionQueue;
use rdkafka::consumer::{Consumer, DefaultConsumerContext, StreamConsumer};
use rdkafka::error::KafkaResult;
use rdkafka::{ClientConfig, Message as _, TopicPartitionList};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::clickhouse::{
    self as ch, EventRow, STATUS_OK, events_insert_running, insert_alerts, insert_events,
    insert_issues, insert_running, max_offsets, partition_max_offset, resume_offset,
};
use batch::{Batcher, Message, first_unwritten, insert_chunks, is_new, start_offsets};
use capture::KafkaProducer;
pub use config::Config;
pub use counters::Recorder;
use metrics::Metrics;
use process::{Processed, Processor, alert_outputs};

/// `group.id` of the consumer. librdkafka refuses `assign` without one, but the consumer never
/// subscribes, so it never joins the group, and it never commits offsets.
pub const CONSUMER_GROUP_ID: &str = "rastro";
/// Prefetch limit per partition queue, in KiB (librdkafka `queued.max.messages.kbytes`).
const PREFETCH_KBYTES: &str = "16384";
/// Timeout of the metadata and watermark requests to Kafka.
const KAFKA_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the detector's clock moves without events.
const CLOCK_TICK: Duration = Duration::from_secs(1);
/// How often the consumer lag is measured.
const LAG_TICK: Duration = Duration::from_secs(5);

/// Runs `rastro serve` with the environment configuration until a task fails.
pub fn serve() -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::INFO)
        .init();
    let config = Config::from_env()?;
    // One worker per hardware thread (§7.5, D11).
    let workers = std::thread::available_parallelism().map_or(1, NonZero::get);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .context("starting the tokio runtime")?;
    runtime.block_on(run_all(config))?;
    Ok(ExitCode::SUCCESS)
}

/// Runs the consumer, the HTTP capture on `RASTRO_HTTP_ADDR` and `GET /metrics` on
/// `RASTRO_METRICS_ADDR` together until one of them fails; never returns `Ok`.
pub async fn run_all(config: Config) -> anyhow::Result<()> {
    let metrics = Arc::new(Metrics::new());
    let recorder: Arc<dyn Recorder> = metrics.clone();
    let producer = KafkaProducer::new(&config.kafka_brokers, &config.kafka_topic)?;
    let http = TcpListener::bind(&config.http_addr)
        .await
        .with_context(|| format!("binding the HTTP capture to {}", config.http_addr))?;
    let exposition = TcpListener::bind(&config.metrics_addr)
        .await
        .with_context(|| format!("binding the metrics server to {}", config.metrics_addr))?;
    tracing::info!(http = %config.http_addr, metrics = %config.metrics_addr, "listening");
    let capture = axum::serve(http, capture::router(producer, recorder.clone()));
    let scrape = axum::serve(exposition, metrics::router(metrics));
    tokio::select! {
        result = run(config, recorder) => result,
        result = capture.into_future() => {
            result.context("the HTTP capture stopped")?;
            bail!("the HTTP capture stopped")
        }
        result = scrape.into_future() => {
            result.context("the metrics server stopped")?;
            bail!("the metrics server stopped")
        }
    }
}

/// What the partition tasks share.
struct Shared {
    client: Client,
    /// Worker threads of the runtime, the most parts a batch is prepared in.
    workers: usize,
    processor: Processor,
    recorder: Arc<dyn Recorder>,
    /// Next offset to write per partition, after the last confirmed `INSERT`; -1 when unknown.
    positions: BTreeMap<u16, AtomicI64>,
}

/// Consumes, processes and writes until a task fails; never returns `Ok`.
pub async fn run(config: Config, recorder: Arc<dyn Recorder>) -> anyhow::Result<()> {
    let rules = Rules::load(&config.rules_path).context("loading grouping rules")?;
    let spike_config =
        SpikeConfig::load(&config.spikes_config).context("loading spike configuration")?;
    let store = SymbolStore::new(&config.symbol_dir, config.symbol_cache_bytes).with_warnings(
        |path, warning| tracing::warn!(path = %path.display(), warning, "symbol set warning"),
    );
    let notify = open_notify(&config.notify_path)?;
    let client = ch::client(
        &config.clickhouse_url,
        &config.clickhouse_user,
        &config.clickhouse_password,
    );

    // An insert sent by a killed process may still be committing: resuming before it ends would
    // read it again from Kafka.
    retry_forever("waiting for earlier inserts into rastro.events", || async {
        if events_insert_running(&client).await? {
            bail!("an insert into rastro.events is still running");
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
    let max_offsets = retry_forever("reading resume offsets", || max_offsets(&client)).await;
    let now_ms = unix_ms();
    let counts = retry_forever("reading counts of the last hour", || {
        ch::bucket_counts(
            &client,
            now_ms,
            spike_config.bucket_seconds,
            spike_config.baseline_buckets,
        )
    })
    .await;
    let monitor = Monitor::restore(&spike_config, counts, now_ms);
    let (publish, published) = unbounded_channel();
    let processor = Processor::new(store, rules, monitor, publish);

    let consumer = Arc::new(create_consumer(&config)?);
    let topic = config.kafka_topic.clone();
    let partitions =
        retry_forever("reading topic partitions", || {
            let consumer = consumer.clone();
            let topic = topic.clone();
            async move {
                tokio::task::spawn_blocking(move || topic_partitions(&consumer, &topic)).await?
            }
        })
        .await;
    let starts = start_offsets(&partitions, &max_offsets);

    // Split before assigning: librdkafka 2.16.0 then never forwards these partitions to the main
    // queue, so no message can be fetched before its partition task listens.
    let mut queues = Vec::with_capacity(partitions.len());
    for &partition in &partitions {
        let queue = consumer
            .split_partition_queue(&topic, i32::from(partition))
            .with_context(|| format!("splitting the queue of partition {partition}"))?;
        queues.push((partition, queue));
    }
    let mut assignment = TopicPartitionList::new();
    for &(partition, offset) in &starts {
        assignment
            .add_partition_offset(&topic, i32::from(partition), offset)
            .with_context(|| format!("assigning partition {partition}"))?;
        tracing::info!(partition, ?offset, "assigned");
    }
    consumer
        .assign(&assignment)
        .context("assigning partitions")?;

    let shared = Arc::new(Shared {
        client,
        workers: std::thread::available_parallelism().map_or(1, NonZero::get),
        processor,
        recorder,
        positions: partitions
            .iter()
            .map(|&p| {
                let next = resume_offset(&max_offsets, p).map_or(-1, |next| next as i64);
                (p, AtomicI64::new(next))
            })
            .collect(),
    });
    let mut tasks = JoinSet::new();
    tasks.spawn(main_queue(consumer.clone()));
    for (partition, queue) in queues {
        let next = resume_offset(&max_offsets, partition);
        tasks.spawn(partition_task(shared.clone(), partition, queue, next));
    }
    tasks.spawn(publish_task(shared.clone(), published, notify));
    tasks.spawn(clock_task(shared.clone()));
    tasks.spawn(lag_task(shared.clone(), consumer, topic));

    // Every task runs forever: the first one to end takes the process down, and the restart
    // resumes from ClickHouse.
    match tasks.join_next().await {
        Some(Ok(Err(error))) => Err(error),
        Some(Ok(Ok(()))) | None => bail!("a pipeline task stopped"),
        Some(Err(error)) => Err(error).context("a pipeline task panicked"),
    }
}

fn create_consumer(config: &Config) -> anyhow::Result<StreamConsumer> {
    ClientConfig::new()
        .set("bootstrap.servers", &config.kafka_brokers)
        .set("client.id", "rastro-serve")
        .set("group.id", CONSUMER_GROUP_ID)
        .set("enable.auto.commit", "false")
        .set("enable.auto.offset.store", "false")
        .set("enable.partition.eof", "false")
        .set("auto.offset.reset", "earliest")
        .set("queued.max.messages.kbytes", PREFETCH_KBYTES)
        .create()
        .context("creating the Kafka consumer")
}

/// Partition ids of `topic`, sorted. Blocks on a metadata request.
fn topic_partitions(consumer: &StreamConsumer, topic: &str) -> anyhow::Result<Vec<u16>> {
    let metadata = consumer
        .fetch_metadata(Some(topic), KAFKA_REQUEST_TIMEOUT)
        .context("fetching topic metadata")?;
    let found = metadata
        .topics()
        .iter()
        .find(|t| t.name() == topic)
        .with_context(|| format!("topic {topic} is not in the metadata"))?;
    if let Some(error) = found.error() {
        bail!("topic {topic}: {error:?}");
    }
    let mut partitions = found
        .partitions()
        .iter()
        .map(|p| u16::try_from(p.id()).with_context(|| format!("partition id {}", p.id())))
        .collect::<anyhow::Result<Vec<u16>>>()?;
    if partitions.is_empty() {
        bail!("topic {topic} has no partitions");
    }
    partitions.sort_unstable();
    Ok(partitions)
}

/// Serves the consumer's events. Every partition has its own queue, so a message here means a
/// partition escaped its split; the process exits rather than drop or reorder it.
async fn main_queue(consumer: Arc<StreamConsumer>) -> anyhow::Result<()> {
    loop {
        match consumer.recv().await {
            Ok(message) => bail!(
                "message of partition {} at offset {} arrived on the main queue",
                message.partition(),
                message.offset()
            ),
            Err(error) => tracing::warn!(%error, "kafka consumer"),
        }
    }
}

type PartitionQueue = StreamPartitionQueue<DefaultConsumerContext>;

/// The loop of one partition: one batch at a time, the next read only after the previous one is
/// in ClickHouse.
async fn partition_task(
    shared: Arc<Shared>,
    partition: u16,
    queue: PartitionQueue,
    mut next: Option<u64>,
) -> anyhow::Result<()> {
    let mut batcher = Batcher::new();
    loop {
        let messages = next_batch(&queue, &mut batcher, &mut next, partition).await;
        write_batch(&shared, partition, messages).await?;
    }
}

/// Waits for the next batch of the partition (§7.1). Offsets already written are skipped.
async fn next_batch(
    queue: &PartitionQueue,
    batcher: &mut Batcher,
    next: &mut Option<u64>,
    partition: u16,
) -> Vec<Message> {
    loop {
        if batcher.is_due(std::time::Instant::now()) {
            return batcher.take();
        }
        let received = match batcher.deadline() {
            None => recv(queue, partition).await,
            Some(deadline) => {
                let deadline = tokio::time::Instant::from_std(deadline);
                match tokio::time::timeout_at(deadline, recv(queue, partition)).await {
                    Ok(received) => received,
                    Err(_) => return batcher.take(),
                }
            }
        };
        let message = match received {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(partition, %error, "kafka partition queue");
                continue;
            }
        };
        if !is_new(message.offset, *next) {
            tracing::warn!(
                partition,
                offset = message.offset,
                "skipping an offset already read"
            );
            continue;
        }
        *next = Some(message.offset + 1);
        if let Some(batch) = batcher.push(message, std::time::Instant::now()) {
            return batch;
        }
    }
}

/// The next message of the queue, detached. Cancel-safe: a message leaves the queue only when
/// the future completes.
async fn recv(queue: &PartitionQueue, partition: u16) -> KafkaResult<Message> {
    let message = queue.recv().await?;
    Ok(Message {
        partition,
        offset: u64::try_from(message.offset()).unwrap_or_default(),
        payload: message.payload().map(<[u8]>::to_vec).unwrap_or_default(),
    })
}

/// Processes one batch and writes it: issues first, then its rows in offset order, each `INSERT`
/// retried until ClickHouse confirms it.
async fn write_batch(
    shared: &Arc<Shared>,
    partition: u16,
    messages: Vec<Message>,
) -> anyhow::Result<()> {
    let Some(last_offset) = messages.last().map(|m| m.offset) else {
        return Ok(());
    };
    shared.recorder.events_consumed(messages.len() as u64);
    let received_ms = unix_ms();
    let processed = process_batch(shared, messages, received_ms).await?;
    let Processed {
        rows,
        issues,
        frames,
        sent_at_ms,
    } = processed;

    // An issue row written before its events is rewritten, never lost, when a restart reprocesses
    // the batch (§7.4).
    if !issues.is_empty() {
        retry_forever("inserting into rastro.issues", || {
            insert_issues(&shared.client, &issues)
        })
        .await;
        shared.recorder.issues_created(issues.len() as u64);
    }

    for chunk in insert_chunks(&rows) {
        write_events(shared, partition, &rows[chunk]).await;
    }
    let confirmed_ms = unix_ms();
    if let Some(position) = shared.positions.get(&partition) {
        position.store(last_offset as i64 + 1, Ordering::Relaxed);
    }
    report_rows(&*shared.recorder, &rows, &frames, &sent_at_ms, confirmed_ms);
    Ok(())
}

/// Runs the CPU work of a batch in `spawn_blocking` (§7.5): the messages split into consecutive
/// parts of at least [`MIN_PREPARE_PART`] messages, at most one per worker thread, prepared in
/// parallel and joined in order. All the load of a partition can come from one `distinct_id`, so
/// one partition's batches must use more than one core.
async fn process_batch(
    shared: &Arc<Shared>,
    mut messages: Vec<Message>,
    received_ms: i64,
) -> anyhow::Result<Processed> {
    let mut parts = Vec::new();
    for len in part_lens(messages.len(), shared.workers).into_iter().rev() {
        let part = messages.split_off(messages.len() - len);
        let worker = shared.clone();
        parts.push(tokio::task::spawn_blocking(move || {
            worker.processor.prepare(&part, received_ms)
        }));
    }
    let mut prepared = Vec::with_capacity(parts.len());
    for part in parts.into_iter().rev() {
        prepared.push(part.await.context("processing a batch")?);
    }
    let worker = shared.clone();
    tokio::task::spawn_blocking(move || worker.processor.finish(prepared, received_ms))
        .await
        .context("processing a batch")
}

/// Smallest part of a batch prepared on its own thread.
const MIN_PREPARE_PART: usize = 256;

/// Lengths of the consecutive parts `len` messages split into: as many as `workers` allows with
/// at least [`MIN_PREPARE_PART`] messages each (one part when the batch is smaller), as even as
/// possible, in order.
fn part_lens(len: usize, workers: usize) -> Vec<usize> {
    let parts = (len / MIN_PREPARE_PART).clamp(1, workers.max(1));
    (0..parts)
        .map(|i| len / parts + usize::from(i < len % parts))
        .collect()
}

/// Writes rows of one partition, in offset order, as one atomic `INSERT`, retrying with growing
/// waits until ClickHouse confirms it. When an attempt fails, its outcome is unknown: the rows
/// may be in. So before the next attempt it waits until the server no longer runs the statement
/// and drops the rows up to the partition's `max(kafka_offset)`; a retry never writes a row twice.
async fn write_events(shared: &Shared, partition: u16, rows: &[EventRow]) {
    let mut rows = rows;
    let mut backoff = Backoff::new();
    while !rows.is_empty() {
        let query_id = Uuid::new_v4().to_string();
        let started = std::time::Instant::now();
        match insert_events(&shared.client, rows, Some(&query_id)).await {
            Ok(()) => {
                shared
                    .recorder
                    .insert_seconds(started.elapsed().as_secs_f64());
                return;
            }
            Err(error) => tracing::warn!(
                partition,
                rows = rows.len(),
                error = format!("{error:#}"),
                "insert into rastro.events failed"
            ),
        }
        loop {
            tokio::time::sleep(backoff.next_delay()).await;
            match settle(&shared.client, partition, &query_id).await {
                Ok(Some(max_offset)) => {
                    let written = first_unwritten(rows, max_offset);
                    if written > 0 {
                        tracing::warn!(partition, written, "rows of the failed insert were in");
                    }
                    rows = &rows[written..];
                    break;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    partition,
                    error = format!("{error:#}"),
                    "cannot settle a failed insert yet"
                ),
            }
        }
    }
}

/// `None` while the statement `query_id` still runs; then `Some` of the partition's
/// `max(kafka_offset)` (itself `None` without rows).
async fn settle(
    client: &Client,
    partition: u16,
    query_id: &str,
) -> anyhow::Result<Option<Option<u64>>> {
    if insert_running(client, query_id).await? {
        return Ok(None);
    }
    Ok(Some(partition_max_offset(client, partition).await?))
}

/// Reports the counts of rows ClickHouse has just confirmed.
fn report_rows(
    recorder: &dyn Recorder,
    rows: &[EventRow],
    frames: &[(&'static str, String, u64)],
    sent_at_ms: &[i64],
    confirmed_ms: i64,
) {
    let ok = rows.iter().filter(|row| row.status == STATUS_OK).count();
    recorder.rows_written(ok as u64);
    let mut dead: BTreeMap<&str, u64> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.status != STATUS_OK) {
        *dead.entry(row.dead_reason.as_str()).or_default() += 1;
    }
    for (reason, count) in dead {
        recorder.rows_dead(reason, count);
    }
    for (lang, outcome, count) in frames {
        recorder.frames(lang, outcome, *count);
    }
    for &sent in sent_at_ms {
        recorder.event_latency_seconds((confirmed_ms - sent) as f64 / 1000.0);
    }
}

/// Writes every spike's alert to `rastro.alerts` and every notification to the notification file,
/// in the order the detector made them.
async fn publish_task(
    shared: Arc<Shared>,
    mut published: UnboundedReceiver<Vec<Output>>,
    mut notify: File,
) -> anyhow::Result<()> {
    while let Some(outputs) = published.recv().await {
        let alerts = alert_outputs(outputs);
        if alerts.spikes > 0 {
            shared.recorder.spikes(alerts.spikes);
        }
        if !alerts.rows.is_empty() {
            retry_forever("inserting into rastro.alerts", || {
                insert_alerts(&shared.client, &alerts.rows)
            })
            .await;
            for row in &alerts.rows {
                shared.recorder.alerts(&row.status, 1);
            }
        }
        if !alerts.notifications.is_empty() {
            let mut lines = Vec::new();
            for notification in alerts.notifications {
                serde_json::to_writer(&mut lines, &Output::Notification(notification))?;
                lines.push(b'\n');
            }
            retry_forever("appending notifications", || {
                let result = notify.write_all(&lines).and_then(|()| notify.flush());
                std::future::ready(result.context("writing the notification file"))
            })
            .await;
        }
    }
    bail!("the alert channel closed")
}

/// Moves the detector's clock every second, so buckets close and digests go out without events,
/// and reports the symbol cache.
async fn clock_task(shared: Arc<Shared>) -> anyhow::Result<()> {
    let mut tick = tokio::time::interval(CLOCK_TICK);
    loop {
        tick.tick().await;
        shared.processor.advance_to(unix_ms());
        shared.recorder.symbol_cache(shared.processor.cache_stats());
    }
}

/// Measures the lag of every partition: its high watermark minus the next offset to write.
async fn lag_task(
    shared: Arc<Shared>,
    consumer: Arc<StreamConsumer>,
    topic: String,
) -> anyhow::Result<()> {
    let mut tick = tokio::time::interval(LAG_TICK);
    loop {
        tick.tick().await;
        let (consumer, topic) = (consumer.clone(), topic.clone());
        let partitions: Vec<u16> = shared.positions.keys().copied().collect();
        let watermarks = tokio::task::spawn_blocking(move || {
            partitions
                .into_iter()
                .filter_map(|p| {
                    let marks =
                        consumer.fetch_watermarks(&topic, i32::from(p), KAFKA_REQUEST_TIMEOUT);
                    marks.ok().map(|marks| (p, marks))
                })
                .collect::<Vec<_>>()
        })
        .await
        .context("reading watermarks")?;
        for (partition, (low, high)) in watermarks {
            let next = shared.positions[&partition].load(Ordering::Relaxed);
            let from = if next < 0 { low } else { next };
            shared
                .recorder
                .consumer_lag(partition, u64::try_from(high - from).unwrap_or(0));
        }
    }
}

/// Opens the notification file for appending, creating it and its directory.
fn open_notify(path: &Path) -> anyhow::Result<File> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

/// Runs `attempt` until it succeeds, waiting longer after each failure.
async fn retry_forever<T, F, Fut>(what: &str, mut attempt: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    let mut backoff = Backoff::new();
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => {
                let delay = backoff.next_delay();
                tracing::warn!(
                    what,
                    error = format!("{error:#}"),
                    retry_in_ms = delay.as_millis() as u64,
                    "retrying"
                );
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// Waits that double from [`Backoff::FIRST`] up to [`Backoff::LAST`].
#[derive(Debug)]
struct Backoff {
    next: Duration,
}

impl Backoff {
    const FIRST: Duration = Duration::from_millis(100);
    const LAST: Duration = Duration::from_secs(10);

    fn new() -> Self {
        Self { next: Self::FIRST }
    }

    fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(Self::LAST);
        delay
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_ten_seconds() {
        let mut backoff = Backoff::new();
        let delays: Vec<u128> = (0..9).map(|_| backoff.next_delay().as_millis()).collect();
        assert_eq!(
            delays,
            [100, 200, 400, 800, 1600, 3200, 6400, 10_000, 10_000]
        );
    }

    #[test]
    fn batches_split_into_even_parts_of_a_minimum_size() {
        assert_eq!(part_lens(0, 12), [0]);
        assert_eq!(part_lens(10, 12), [10]);
        assert_eq!(part_lens(MIN_PREPARE_PART * 2 - 1, 12), [511]);
        assert_eq!(part_lens(1030, 12), [258, 258, 257, 257]);
        assert_eq!(part_lens(20_000, 12).len(), 12);
        assert_eq!(part_lens(20_000, 12).iter().sum::<usize>(), 20_000);
        assert_eq!(part_lens(20_000, 0), [20_000]);
    }
}
