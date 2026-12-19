//! Command-line argument parsing and execution entry point (Phase 1 Python parity).

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{AppError, ExitStatus};
use crate::splitter::{default_output_dir, PdfSplitter, SplitOptions};

/// Parsed CLI action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Split {
        input_file: PathBuf,
        output_dir: Option<PathBuf>,
        max_depth: usize,
        dry_run: bool,
    },
}

/// Renders `--help` usage documentation.
#[must_use]
pub fn help_text() -> String {
    concat!(
        "pdf-splitter ",
        env!("CARGO_PKG_VERSION"),
        "\nSplit a PDF file into multiple files based on its outline (bookmarks).\n\n",
        "USAGE:\n",
        "    pdf-splitter [OPTIONS] <INPUT_FILE>\n\n",
        "ARGS:\n",
        "    <INPUT_FILE>    Path to the input PDF file\n\n",
        "OPTIONS:\n",
        "    -o, --output <DIR>         Directory to save the split PDF files\n",
        "    -d, --max-depth <DEPTH>    Maximum depth of the outline to process [default: 1]\n",
        "        --dry-run              Print the planned split without writing PDF files\n",
        "    -h, --help                 Print help information\n",
        "    -V, --version              Print version information\n"
    )
    .to_string()
}

/// Parses raw command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, AppError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let tokens: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut idx = 0usize;
    let mut input_file: Option<PathBuf> = None;
    let mut output_dir: Option<PathBuf> = None;
    let mut max_depth: usize = 1;
    let mut dry_run = false;
    let mut positional_only = false;

    while idx < tokens.len() {
        let tok = &tokens[idx];
        idx += 1;

        if !positional_only {
            if tok == "--" {
                positional_only = true;
                continue;
            }
            if tok == "-h" || tok == "--help" {
                return Ok(CliAction::Help);
            }
            if tok == "-V" || tok == "--version" {
                return Ok(CliAction::Version);
            }
            if tok == "--dry-run" {
                dry_run = true;
                continue;
            }
            if tok == "-o" || tok == "--output" {
                let val = tokens.get(idx).ok_or_else(|| {
                    AppError::Usage(format!("option '{tok}' requires a directory argument"))
                })?;
                idx += 1;
                output_dir = Some(PathBuf::from(val));
                continue;
            }
            if let Some(val) = tok
                .strip_prefix("--output=")
                .or_else(|| tok.strip_prefix("-o="))
            {
                output_dir = Some(PathBuf::from(val));
                continue;
            }
            if tok == "-d" || tok == "--max-depth" {
                let val = tokens.get(idx).ok_or_else(|| {
                    AppError::Usage(format!("option '{tok}' requires an integer argument"))
                })?;
                idx += 1;
                max_depth = parse_max_depth(val)?;
                continue;
            }
            if let Some(val) = tok
                .strip_prefix("--max-depth=")
                .or_else(|| tok.strip_prefix("-d="))
            {
                max_depth = parse_max_depth(val)?;
                continue;
            }
            if tok.starts_with('-') && tok != "-" {
                return Err(AppError::Usage(format!(
                    "unrecognized option '{tok}' (try '--help')"
                )));
            }
        }

        if input_file.is_some() {
            return Err(AppError::Usage(format!(
                "unexpected extra positional argument '{tok}'"
            )));
        }
        input_file = Some(PathBuf::from(tok));
    }

    let Some(input_file) = input_file else {
        return Err(AppError::Usage(
            "missing required argument <INPUT_FILE> (try '--help')".to_string(),
        ));
    };

    Ok(CliAction::Split {
        input_file,
        output_dir,
        max_depth,
        dry_run,
    })
}

fn parse_max_depth(raw: &str) -> Result<usize, AppError> {
    let parsed = raw
        .parse::<isize>()
        .map_err(|_| AppError::Usage(format!("invalid integer value '{raw}' for '--max-depth'")))?;
    if parsed < 1 {
        return Err(AppError::Usage(format!(
            "'--max-depth' must be >= 1 (got {parsed})"
        )));
    }
    usize::try_from(parsed)
        .map_err(|_| AppError::Usage(format!("invalid '--max-depth' value '{raw}'")))
}

/// Runs the CLI against abstract `stdout` and `stderr` writers, returning an [`ExitStatus`].
pub fn run_cli<I, S, WOut, WErr>(args: I, stdout: &mut WOut, stderr: &mut WErr) -> ExitStatus
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
    WOut: Write,
    WErr: Write,
{
    let action = match parse_args(args) {
        Ok(a) => a,
        Err(err) => {
            let _ = writeln!(stderr, "Error: {err}");
            return err.exit_status();
        }
    };

    match action {
        CliAction::Help => {
            let _ = write!(stdout, "{}", help_text());
            ExitStatus::Ok
        }
        CliAction::Version => {
            let _ = writeln!(stdout, "pdf-splitter {}", env!("CARGO_PKG_VERSION"));
            ExitStatus::Ok
        }
        CliAction::Split {
            input_file,
            output_dir,
            max_depth,
            dry_run,
        } => execute_split(&input_file, output_dir, max_depth, dry_run, stdout, stderr),
    }
}

fn execute_split<WOut: Write, WErr: Write>(
    input_path: &Path,
    output_dir: Option<PathBuf>,
    max_depth: usize,
    dry_run: bool,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> ExitStatus {
    if !input_path.exists() {
        let _ = writeln!(
            stderr,
            "Error: Input file '{}' not found.",
            input_path.display()
        );
        return ExitStatus::InputPdf;
    }

    let resolved_output = output_dir.unwrap_or_else(|| default_output_dir(input_path));

    let _ = writeln!(stdout, "Input File: {}", input_path.display());
    let _ = writeln!(stdout, "Output Directory: {}", resolved_output.display());
    let _ = writeln!(stdout, "Max Depth: {max_depth}");
    if dry_run {
        let _ = writeln!(stdout, "Dry Run: enabled");
    }

    let splitter = PdfSplitter::new(input_path, &resolved_output);
    let opts = SplitOptions {
        max_depth,
        dry_run,
        preserve_metadata: true,
    };
    match splitter.split(&opts, stdout) {
        Ok(_) => ExitStatus::Ok,
        Err(err) => {
            let _ = writeln!(stderr, "Error: {err}");
            err.exit_status()
        }
    }
}
