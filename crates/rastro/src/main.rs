//! `rastro` binary: the stable command-line interface used by the verification scripts.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use rastro_core::conformance;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "rastro", version, about = "Exception ingestion pipeline")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[allow(
    dead_code,
    reason = "arguments are read once each subcommand is implemented"
)]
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
#[allow(
    dead_code,
    reason = "arguments are read once each subcommand is implemented"
)]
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

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Command::Symbolicate { .. } => "symbolicate",
            Command::Group { .. } => "group",
            Command::Spikes { .. } => "spikes",
            Command::Ecma426 { .. } => "ecma426",
            Command::Serve => "serve",
            Command::Loadgen(_) => "loadgen",
        }
    }
}

fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    match &cli.command {
        Command::Ecma426 {
            suite,
            exclusions,
            report,
        } => ecma426(suite, exclusions, report),
        other => bail!("`rastro {}` is not implemented yet", other.name()),
    }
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
    use super::iso8601;

    #[test]
    fn formats_unix_seconds_as_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_797_465_599), "2026-12-16T23:59:59Z");
    }
}
