//! `rastro` binary: the stable command-line interface used by the verification scripts.

mod clickhouse;
mod loadgen;
mod serve;

use std::io::{self, BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use rastro_core::conformance;
use rastro_core::event::{DeadReason, parse_event};
use rastro_core::grouping::{Rules, group_event};
use rastro_core::spikes::{Monitor, Output, SpikeConfig};
use rastro_core::symbolication::{DEFAULT_CACHE_BYTES, SymbolStore, symbolicate_event};
use serde_json::{Map, Value};

#[derive(Debug, Parser)]
#[command(name = "rastro", version, about = "Exception ingestion pipeline")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Symbolicate a JSONL stream of events from stdin to stdout.
    Symbolicate {
        /// Symbol store directory.
        #[arg(long, value_name = "DIR")]
        symbols: PathBuf,
    },
    /// Assign an issue to each event of a JSONL stream from stdin.
    Group {
        /// Symbol store directory.
        #[arg(long, value_name = "DIR")]
        symbols: PathBuf,
        /// Grouping rules file.
        #[arg(long, value_name = "FILE")]
        rules: PathBuf,
    },
    /// Detect spikes over a JSONL stream of `{"ts","issue_id"}` sorted by `ts`.
    Spikes {
        /// Spike detection configuration file.
        #[arg(long, value_name = "FILE")]
        config: PathBuf,
    },
    /// Run the ECMA-426 conformance suite.
    Ecma426 {
        /// Checkout of tc39/source-map-tests.
        #[arg(long, value_name = "DIR")]
        suite: PathBuf,
        /// Excluded tests with their reason.
        #[arg(long, value_name = "FILE")]
        exclusions: PathBuf,
        /// JSON report output path.
        #[arg(long, value_name = "FILE")]
        report: PathBuf,
    },
    /// Run the full pipeline, configured through `RASTRO_*` environment variables.
    Serve,
    /// Produce events to Kafka from a file or a cycled corpus.
    Loadgen(LoadgenArgs),
}

#[derive(Debug, clap::Args)]
struct LoadgenArgs {
    /// Kafka bootstrap brokers.
    #[arg(long, value_name = "B")]
    brokers: String,
    /// Destination topic.
    #[arg(long, value_name = "T")]
    topic: String,
    /// Run identifier written to `$rastro_run_id`.
    #[arg(long, value_name = "ID")]
    run_id: String,
    /// JSON report output path.
    #[arg(long, value_name = "FILE")]
    report: PathBuf,
    /// Produce each line of this file once, in order.
    #[arg(
        long,
        value_name = "F",
        conflicts_with = "corpus",
        required_unless_present = "corpus"
    )]
    file: Option<PathBuf>,
    /// Cycle over this corpus at `--rate` events/s for `--duration` seconds.
    #[arg(long, value_name = "F", requires_all = ["rate", "duration"])]
    corpus: Option<PathBuf>,
    /// Events per second (with `--corpus`).
    #[arg(long, value_name = "R", requires = "corpus")]
    rate: Option<u64>,
    /// Duration in seconds (with `--corpus`).
    #[arg(long, value_name = "S", requires = "corpus")]
    duration: Option<u64>,
}

fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    match &cli.command {
        Command::Ecma426 {
            suite,
            exclusions,
            report,
        } => ecma426(suite, exclusions, report),
        Command::Symbolicate { symbols } => symbolicate(symbols),
        Command::Group { symbols, rules } => group(symbols, rules),
        Command::Spikes { config } => spikes(config),
        Command::Serve => serve::serve(),
        Command::Loadgen(args) => run_loadgen(args),
    }
}

/// Runs the load generator (§7.7) and writes its JSON report. Exits 1 when a delivery failed.
fn run_loadgen(args: &LoadgenArgs) -> anyhow::Result<ExitCode> {
    let (source, mode) = match (&args.file, &args.corpus, args.rate, args.duration) {
        (Some(file), None, None, None) => (file, loadgen::Mode::File),
        (None, Some(corpus), Some(rate), Some(duration_s)) => {
            (corpus, loadgen::Mode::Corpus { rate, duration_s })
        }
        _ => bail!("use either --file F, or --corpus F with --rate R and --duration S"),
    };
    let report = loadgen::run(&loadgen::Options {
        brokers: &args.brokers,
        topic: &args.topic,
        run_id: &args.run_id,
        source,
        mode,
    })?;
    if let Some(dir) = args.report.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(&args.report, format!("{:#}\n", report.to_json()))
        .with_context(|| format!("writing {}", args.report.display()))?;
    println!(
        "loadgen: run_id={} acked={} failed={}",
        report.run_id, report.acked, report.failed
    );
    Ok(if report.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Runs the conformance suite, prints the summary line and writes the §9 report.
fn ecma426(suite: &Path, exclusions: &Path, report: &Path) -> anyhow::Result<ExitCode> {
    let outcome = conformance::run_dir(suite, exclusions)?;
    println!("{}", outcome.summary_line());
    for name in &outcome.unexcused {
        eprintln!("ecma426: failure without exclusion: {name}");
    }
    let json = outcome.report(&utc_now_iso8601());
    if let Some(dir) = report.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(report, format!("{json:#}\n"))
        .with_context(|| format!("writing {}", report.display()))?;
    Ok(ExitCode::from(outcome.exit_code() as u8))
}

/// Symbolicates JSONL events from stdin to stdout, one output line per non-blank input line,
/// in order. Invalid and dead events are echoed with a top-level `dead_reason`. Warnings of the
/// symbol sets (an R8 mapping version newer than the supported one) go to stderr.
fn symbolicate(symbols: &Path) -> anyhow::Result<ExitCode> {
    let store = SymbolStore::new(symbols, symbol_cache_bytes()?).with_warnings(|path, warning| {
        eprintln!("symbolicate: {}: {warning}", path.display());
    });
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut output = BufWriter::new(io::stdout().lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let payload = trim_line_end(&line);
        if payload.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record = match parse_event(payload) {
            Err(invalid) => dead_record(payload, invalid.reason()),
            Ok(mut event) => match symbolicate_event(&mut event, &store) {
                Ok(()) => serde_json::to_value(&event)?,
                Err(_) => dead_record(payload, DeadReason::CorruptSymbolSet),
            },
        };
        serde_json::to_writer(&mut output, &record)?;
        output.write_all(b"\n")?;
    }
    output.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Symbolicates and groups JSONL events from stdin (§5), writing one record per non-blank input
/// line, in order: `{"uuid","issue_id","fingerprint","fingerprint_source"}`, or
/// `{"uuid","dead_reason"}` for invalid and dead events. A rules file that cannot be loaded
/// fails the command before reading any event.
fn group(symbols: &Path, rules: &Path) -> anyhow::Result<ExitCode> {
    let rules = Rules::load(rules).context("loading grouping rules")?;
    let store = SymbolStore::new(symbols, symbol_cache_bytes()?).with_warnings(|path, warning| {
        eprintln!("group: {}: {warning}", path.display());
    });
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut output = BufWriter::new(io::stdout().lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let payload = trim_line_end(&line);
        if payload.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record = match parse_event(payload) {
            Err(invalid) => dead_group_record(payload, invalid.reason()),
            Ok(mut event) => match symbolicate_event(&mut event, &store) {
                Err(_) => dead_group_record(payload, DeadReason::CorruptSymbolSet),
                Ok(()) => {
                    let grouping = group_event(&event, &rules);
                    serde_json::json!({
                        "uuid": event.uuid.map(|uuid| uuid.to_string()),
                        "issue_id": grouping.issue_id.to_string(),
                        "fingerprint": grouping.fingerprint,
                        "fingerprint_source": grouping.source.as_str(),
                    })
                }
            },
        };
        serde_json::to_writer(&mut output, &record)?;
        output.write_all(b"\n")?;
    }
    output.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Runs spike detection and alerting (§6) over JSONL `{"ts","issue_id"}` from stdin sorted by
/// `ts` (Unix ms), writing the `spike`, `alert` and `notification` objects in time order. Buckets
/// use the `ts` of the input (D21). A line that is not such an object, or a `ts` older than the
/// previous one, fails the command.
fn spikes(config: &Path) -> anyhow::Result<ExitCode> {
    let config = SpikeConfig::load(config).context("loading spike configuration")?;
    let mut monitor = Monitor::new(&config);
    let stdin = io::stdin();
    let mut output = BufWriter::new(io::stdout().lock());
    let mut last_ts = i64::MIN;
    for (index, line) in stdin.lock().lines().enumerate() {
        let line = line.context("reading stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let (ts, issue_id) = parse_spike_input(&line)
            .with_context(|| format!("line {}: expected {{\"ts\",\"issue_id\"}}", index + 1))?;
        if ts < last_ts {
            bail!(
                "line {}: ts {ts} is older than the previous {last_ts}; input must be sorted by ts",
                index + 1
            );
        }
        last_ts = ts;
        write_outputs(&mut output, &monitor.observe(&issue_id, ts))?;
    }
    write_outputs(&mut output, &monitor.finish())?;
    output.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// `ts` (integer Unix ms) and `issue_id` (string) of a `rastro spikes` input line.
fn parse_spike_input(line: &str) -> anyhow::Result<(i64, String)> {
    let value: Value = serde_json::from_str(line)?;
    let ts = value
        .get("ts")
        .and_then(Value::as_i64)
        .context("`ts` must be an integer of Unix milliseconds")?;
    let issue_id = value
        .get("issue_id")
        .and_then(Value::as_str)
        .context("`issue_id` must be a string")?;
    Ok((ts, issue_id.to_owned()))
}

fn write_outputs(output: &mut impl Write, objects: &[Output]) -> anyhow::Result<()> {
    for object in objects {
        serde_json::to_writer(&mut *output, object)?;
        output.write_all(b"\n")?;
    }
    Ok(())
}

/// The dead record of `rastro group`: the `uuid` of the input object as it came (`null` when
/// absent or when the line is not a JSON object) and the reason.
fn dead_group_record(payload: &[u8], reason: DeadReason) -> Value {
    let uuid = match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(mut object)) => object.remove("uuid").unwrap_or(Value::Null),
        _ => Value::Null,
    };
    serde_json::json!({"uuid": uuid, "dead_reason": reason.as_str()})
}

/// `RASTRO_SYMBOL_CACHE_BYTES`, or 1 GiB when unset.
fn symbol_cache_bytes() -> anyhow::Result<u64> {
    match std::env::var("RASTRO_SYMBOL_CACHE_BYTES") {
        Ok(value) => parse_cache_bytes(&value),
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_CACHE_BYTES),
        Err(error) => Err(error).context("reading RASTRO_SYMBOL_CACHE_BYTES"),
    }
}

/// A `RASTRO_SYMBOL_CACHE_BYTES` value: a byte count, 0 to disable the cache.
fn parse_cache_bytes(value: &str) -> anyhow::Result<u64> {
    value
        .trim()
        .parse()
        .with_context(|| format!("RASTRO_SYMBOL_CACHE_BYTES={value:?} is not a byte count"))
}

fn trim_line_end(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// The original event with a top-level `dead_reason`, or `{"raw": <line>}` when the line is not
/// a JSON object.
fn dead_record(payload: &[u8], reason: DeadReason) -> Value {
    let mut record = match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(object)) => object,
        _ => {
            let mut object = Map::new();
            object.insert(
                "raw".to_owned(),
                Value::String(String::from_utf8_lossy(payload).into_owned()),
            );
            object
        }
    };
    record.insert("dead_reason".to_owned(), Value::from(reason.as_str()));
    Value::Object(record)
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
fn utc_now_iso8601() -> String {
    iso8601(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn iso8601(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_seconds_as_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_797_465_599), "2026-12-16T23:59:59Z");
    }

    #[test]
    fn dead_records_keep_the_event_or_the_raw_line() {
        let object = dead_record(br#"{"event":"x","n":1}"#, DeadReason::InvalidSchema);
        assert_eq!(
            object,
            serde_json::json!({"event": "x", "n": 1, "dead_reason": "invalid_schema"})
        );
        let raw = dead_record(b"{not json", DeadReason::InvalidJson);
        assert_eq!(
            raw,
            serde_json::json!({"raw": "{not json", "dead_reason": "invalid_json"})
        );
        let array = dead_record(b"[1]", DeadReason::InvalidSchema);
        assert_eq!(array["raw"], "[1]");
    }

    #[test]
    fn dead_group_records_keep_the_uuid() {
        let record = dead_group_record(
            br#"{"event":"x","uuid":"0193a1b0-0000-4000-8000-000000000001"}"#,
            DeadReason::InvalidSchema,
        );
        assert_eq!(
            record,
            serde_json::json!({"uuid": "0193a1b0-0000-4000-8000-000000000001",
                               "dead_reason": "invalid_schema"})
        );
        let raw = dead_group_record(b"{not json", DeadReason::InvalidJson);
        assert_eq!(
            raw,
            serde_json::json!({"uuid": null, "dead_reason": "invalid_json"})
        );
    }

    #[test]
    fn spike_input_lines_need_ts_and_issue_id() {
        assert_eq!(
            parse_spike_input(r#"{"ts":1700000000000,"issue_id":"a"}"#).unwrap(),
            (1_700_000_000_000, "a".to_owned())
        );
        assert!(parse_spike_input(r#"{"ts":"1","issue_id":"a"}"#).is_err());
        assert!(parse_spike_input(r#"{"ts":1.5,"issue_id":"a"}"#).is_err());
        assert!(parse_spike_input(r#"{"ts":1}"#).is_err());
        assert!(parse_spike_input("not json").is_err());
    }

    #[test]
    fn line_ends_are_trimmed() {
        assert_eq!(trim_line_end(b"{}\r\n"), b"{}");
        assert_eq!(trim_line_end(b"{}\n"), b"{}");
        assert_eq!(trim_line_end(b"{}"), b"{}");
    }
}
