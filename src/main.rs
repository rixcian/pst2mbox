//! Command line of pst2mbox.

mod wizard;

use clap::Parser;
use pst2mbox::convert::{self, parse_date, Options};
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

const DISCLAIMER: &str =
    "Provided \"as is\" without warranty. The authors accept no liability for lost or damaged data.\n\
     Always keep a backup of your original PST/OST files.";

const EXAMPLES: &str = "\
Examples:
  pst2mbox archive.pst output.mbox
  pst2mbox --split-folders archive.pst ./folders/
  pst2mbox --from-date 2024-01-01 --to-date 2024-12-31 --folder Inbox archive.pst inbox.mbox
  pst2mbox --search invoice --extract-attachments ./files/ archive.pst invoices.mbox
  pst2mbox --metadata-csv report.csv archive.pst output.mbox
  pst2mbox --stats-only archive.pst

Exit status: 0 = complete, 1 = failed or output incomplete, 2 = wrong usage";

/// Convert Microsoft Outlook PST/OST files to mbox
#[derive(Parser)]
#[command(version, after_help = EXAMPLES)]
struct Cli {
    /// PST or OST file to read (never modified)
    pst_file: PathBuf,
    /// Mbox file to write, or directory with --split-folders
    #[arg(required_unless_present_any = ["stats_only", "dry_run", "metadata_csv", "metadata_json"])]
    output_file: Option<PathBuf>,

    /// Number of threads [default: one per CPU core]
    #[arg(short = 'j', long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=1024))]
    threads: Option<u16>,
    /// List every converted message
    #[arg(short, long, conflicts_with = "quiet")]
    verbose: bool,
    /// Print only warnings and errors
    #[arg(short, long)]
    quiet: bool,
    /// Replace existing output files without asking
    #[arg(short = 'y', long)]
    overwrite: bool,
    /// Write a separate mbox file for every folder
    #[arg(long)]
    split_folders: bool,
    /// Include items that belong to no folder, e.g. deleted ones
    #[arg(long)]
    include_orphans: bool,

    /// Only emails on or after this date (YYYY-MM-DD, UTC)
    #[arg(long, value_name = "DATE", help_heading = "Filters", value_parser = |s: &str| parse_date(s, false))]
    from_date: Option<chrono::DateTime<chrono::Utc>>,
    /// Only emails on or before this date (YYYY-MM-DD, UTC)
    #[arg(long, value_name = "DATE", help_heading = "Filters", value_parser = |s: &str| parse_date(s, true))]
    to_date: Option<chrono::DateTime<chrono::Utc>>,
    /// Only folders whose path contains this text
    #[arg(long, value_name = "TEXT", help_heading = "Filters")]
    folder: Option<String>,
    /// Only emails whose sender name or address contains this text
    #[arg(long, value_name = "TEXT", help_heading = "Filters")]
    sender: Option<String>,
    /// Only emails with a recipient whose name or address contains this text
    #[arg(long, alias = "to-filter", value_name = "TEXT", help_heading = "Filters")]
    recipient: Option<String>,
    /// Only emails with this text in subject or body
    #[arg(long, value_name = "TEXT", help_heading = "Filters")]
    search: Option<String>,

    /// Also save all attachments as files in this directory
    #[arg(long, value_name = "DIR", help_heading = "Extras")]
    extract_attachments: Option<PathBuf>,
    /// Write a table of all converted emails as CSV
    #[arg(long, value_name = "FILE", help_heading = "Extras")]
    metadata_csv: Option<PathBuf>,
    /// Write a table of all converted emails as JSON
    #[arg(long, value_name = "FILE", help_heading = "Extras")]
    metadata_json: Option<PathBuf>,
    /// Read and convert everything, but write nothing
    #[arg(long, help_heading = "Extras")]
    dry_run: bool,
    /// Only list folders and message counts
    #[arg(long, help_heading = "Extras")]
    stats_only: bool,
}

fn run(options: &Options) -> ExitCode {
    match convert::run(options) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    if std::env::args_os().len() == 1 && io::stdin().is_terminal() {
        return match wizard::collect() {
            Ok(Some(options)) => {
                let code = run(&options);
                wizard::pause();
                code
            }
            Ok(None) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let c = Cli::parse();
    run(&Options {
        input: c.pst_file,
        output: c.output_file,
        verbose: c.verbose,
        quiet: c.quiet,
        overwrite: c.overwrite,
        split_folders: c.split_folders,
        include_orphans: c.include_orphans,
        from: c.from_date,
        to: c.to_date,
        folder: c.folder,
        sender: c.sender,
        recipient: c.recipient,
        search: c.search,
        attachments_dir: c.extract_attachments,
        csv: c.metadata_csv,
        json: c.metadata_json,
        dry_run: c.dry_run,
        stats_only: c.stats_only,
        threads: c.threads.unwrap_or(0).into(),
        ..Default::default()
    })
}
