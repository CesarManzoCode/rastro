//! `rastro` binary: the stable command-line interface used by the verification scripts.

use std::path::PathBuf;

use anyhow::bail;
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

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    bail!("`rastro {}` is not implemented yet", cli.command.name())
}
