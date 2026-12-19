//! Full production CLI argument parser, config merger, shell completion generator,
//! and command dispatcher (`split` [default], `inspect`, `completions`).

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::FileConfig;
use crate::error::{AppError, ExitStatus};
use crate::matter::MatterPolicy;
use crate::regex_lite::Regex;
use crate::splitter::{
    default_output_dir, inspect_document, json_escape, OutputFormat, PdfSplitter, RunLogger,
    SamePagePolicy, SplitOptions,
};

/// Supported shells for `pdf-chapters completions <SHELL>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

impl Shell {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            "powershell" | "pwsh" => Some(Self::PowerShell),
            _ => None,
        }
    }
}

/// Top-level CLI command parsed from `argv`.
#[derive(Debug, Clone)]
pub enum CliAction {
    Help,
    Version,
    Completions(Shell),
    Inspect {
        input_file: PathBuf,
        max_depth: Option<usize>,
        format: OutputFormat,
    },
    Split {
        input_file: PathBuf,
        output_dir: Option<PathBuf>,
        log_file: Option<PathBuf>,
        options: SplitOptions,
    },
}

/// Renders full `--help` usage documentation.
#[must_use]
pub fn help_text() -> String {
    concat!(
        "pdf-chapters ",
        env!("CARGO_PKG_VERSION"),
        "\nFast, formally verified CLI tool for splitting PDF files by outline (bookmarks).\n\n",
        "USAGE:\n",
        "    pdf-chapters [OPTIONS] <INPUT_FILE>\n",
        "    pdf-chapters split [OPTIONS] <INPUT_FILE>\n",
        "    pdf-chapters inspect [OPTIONS] <INPUT_FILE>\n",
        "    pdf-chapters completions <bash|zsh|fish|powershell>\n\n",
        "SUBCOMMANDS:\n",
        "    split          Split a PDF file by outline bookmarks (default when omitted)\n",
        "    inspect        Inspect PDF metadata, page count, and hierarchical outline tree\n",
        "    completions    Print shell completion script to stdout\n\n",
        "SPLIT OPTIONS:\n",
        "    -o, --output <DIR>               Destination directory [default: <stem>_split]\n",
        "    -d, --max-depth <N>              Maximum 1-based outline depth to split [default: 1]\n",
        "        --all-depths                 Process all outline nesting depths without limit\n",
        "        --same-page <POLICY>         Conflict policy: shallowest | deepest [default: shallowest]\n",
        "        --include-unindexed          Emit pages before first bookmark as 'Front Matter'\n",
        "        --front-matter <POLICY>      Front-matter policy: keep | skip [default: keep]\n",
        "        --back-matter <POLICY>       Back-matter policy: keep | skip [default: keep]\n",
        "        --include <REGEX>            Only keep sections whose title matches <REGEX>\n",
        "        --exclude <REGEX>            Skip sections whose title matches <REGEX> (overrides --include)\n",
        "    -i, --ignore-case                Case-insensitive regex matching for --include/--exclude\n",
        "        --min-pages <N>              Skip sections shorter than <N> pages [default: 1]\n",
        "        --start-index <N>            Starting numeric filename prefix [default: 0]\n",
        "        --prefix-width <N>           Minimum zero-padded numeric prefix width [default: auto]\n",
        "        --no-clobber                 Abort if any target output PDF file already exists\n",
        "        --overwrite                  Allow overwriting existing output PDFs (default)\n",
        "        --preserve-metadata          Preserve PDF /Info metadata and set section /Title (default)\n",
        "        --no-metadata                Omit /Info metadata from generated split PDFs\n",
        "        --dry-run                    Preview split plan without creating directories or files\n",
        "        --format <FORMAT>            Output format: text | json [default: text]\n",
        "    -c, --config <FILE>              Load options from .toml, .json, or .yaml/.yml config file\n",
        "    -q, --quiet                      Suppress non-error console output\n",
        "    -v, --verbose                    Print detailed diagnostic messages to stderr\n",
        "        --log-file <FILE>            Append structured execution logs to <FILE>\n",
        "    -h, --help                       Print help information\n",
        "    -V, --version                    Print version information\n\n",
        "EXIT CODES:\n",
        "    0    Success\n",
        "    2    CLI usage, regex, or configuration error\n",
        "    3    Input PDF missing, unreadable, encrypted, or malformed\n",
        "    4    Output I/O error or --no-clobber file collision\n",
        "    5    PDF has no outline or zero writable sections after filtering\n"
    )
    .to_string()
}

#[derive(Default)]
struct RawSplitFlags {
    input_file: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    config_path: Option<PathBuf>,
    max_depth: Option<usize>,
    all_depths: Option<bool>,
    same_page: Option<SamePagePolicy>,
    include_unindexed: Option<bool>,
    front_matter: Option<MatterPolicy>,
    back_matter: Option<MatterPolicy>,
    include: Option<String>,
    exclude: Option<String>,
    ignore_case: Option<bool>,
    min_pages: Option<usize>,
    start_index: Option<usize>,
    prefix_width: Option<usize>,
    no_clobber: Option<bool>,
    preserve_metadata: Option<bool>,
    dry_run: bool,
    format: Option<OutputFormat>,
    quiet: bool,
    verbose: bool,
    log_file: Option<PathBuf>,
}

/// Parses raw command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, AppError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let tokens: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    if tokens.is_empty() {
        return Err(AppError::Usage(
            "missing required argument <INPUT_FILE> (try '--help')".to_string(),
        ));
    }

    match tokens[0].as_str() {
        "-h" | "--help" | "help" => return Ok(CliAction::Help),
        "-V" | "--version" => return Ok(CliAction::Version),
        "completions" => return parse_completions_subcommand(&tokens[1..]),
        "inspect" => return parse_inspect_subcommand(&tokens[1..]),
        "split" => return parse_split_tokens(&tokens[1..]),
        _ => {}
    }

    parse_split_tokens(&tokens)
}

fn parse_completions_subcommand(tokens: &[String]) -> Result<CliAction, AppError> {
    if tokens.iter().any(|t| t == "-h" || t == "--help") {
        return Ok(CliAction::Help);
    }
    if tokens.len() != 1 {
        return Err(AppError::Usage(
            "usage: pdf-chapters completions <bash|zsh|fish|powershell>".to_string(),
        ));
    }
    let shell = Shell::parse(&tokens[0]).ok_or_else(|| {
        AppError::Usage(format!(
            "unsupported shell '{}' (expected bash, zsh, fish, or powershell)",
            tokens[0]
        ))
    })?;
    Ok(CliAction::Completions(shell))
}

fn parse_inspect_subcommand(tokens: &[String]) -> Result<CliAction, AppError> {
    let mut idx = 0usize;
    let mut input_file: Option<PathBuf> = None;
    let mut max_depth: Option<usize> = None;
    let mut format = OutputFormat::Text;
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
            if tok == "-d" || tok == "--max-depth" {
                let val = next_val(tokens, &mut idx, tok)?;
                max_depth = Some(parse_min_usize(val, "--max-depth", 1)?);
                continue;
            }
            if let Some(val) = tok
                .strip_prefix("--max-depth=")
                .or_else(|| tok.strip_prefix("-d="))
            {
                max_depth = Some(parse_min_usize(val, "--max-depth", 1)?);
                continue;
            }
            if tok == "--format" {
                let val = next_val(tokens, &mut idx, tok)?;
                format = parse_format(val)?;
                continue;
            }
            if let Some(val) = tok.strip_prefix("--format=") {
                format = parse_format(val)?;
                continue;
            }
            if tok.starts_with('-') && tok != "-" {
                return Err(AppError::Usage(format!(
                    "unrecognized inspect option '{tok}' (try '--help')"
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
            "inspect requires <INPUT_FILE> (usage: pdf-chapters inspect [OPTIONS] <INPUT_FILE>)"
                .to_string(),
        ));
    };
    Ok(CliAction::Inspect {
        input_file,
        max_depth,
        format,
    })
}

fn parse_split_tokens(tokens: &[String]) -> Result<CliAction, AppError> {
    let mut raw = RawSplitFlags::default();
    let mut idx = 0usize;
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
                raw.dry_run = true;
                continue;
            }
            if tok == "--all-depths" {
                raw.all_depths = Some(true);
                continue;
            }
            if tok == "--include-unindexed" {
                raw.include_unindexed = Some(true);
                continue;
            }
            if tok == "-i" || tok == "--ignore-case" {
                raw.ignore_case = Some(true);
                continue;
            }
            if tok == "--no-clobber" {
                raw.no_clobber = Some(true);
                continue;
            }
            if tok == "--overwrite" {
                raw.no_clobber = Some(false);
                continue;
            }
            if tok == "--preserve-metadata" {
                raw.preserve_metadata = Some(true);
                continue;
            }
            if tok == "--no-metadata" {
                raw.preserve_metadata = Some(false);
                continue;
            }
            if tok == "-q" || tok == "--quiet" {
                raw.quiet = true;
                continue;
            }
            if tok == "-v" || tok == "--verbose" {
                raw.verbose = true;
                continue;
            }

            if let Some(val) = match_opt(tokens, &mut idx, tok, &["-o", "--output"])? {
                raw.output_dir = Some(PathBuf::from(val));
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["-c", "--config"])? {
                raw.config_path = Some(PathBuf::from(val));
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["-d", "--max-depth"])? {
                raw.max_depth = Some(parse_min_usize(&val, "--max-depth", 1)?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--same-page"])? {
                raw.same_page = Some(SamePagePolicy::parse(&val).ok_or_else(|| {
                    AppError::Usage(format!(
                        "invalid '--same-page' value '{val}' (expected 'shallowest' or 'deepest')"
                    ))
                })?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--front-matter"])? {
                raw.front_matter = Some(MatterPolicy::parse(&val).ok_or_else(|| {
                    AppError::Usage(format!(
                        "invalid '--front-matter' value '{val}' (expected 'keep' or 'skip')"
                    ))
                })?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--back-matter"])? {
                raw.back_matter = Some(MatterPolicy::parse(&val).ok_or_else(|| {
                    AppError::Usage(format!(
                        "invalid '--back-matter' value '{val}' (expected 'keep' or 'skip')"
                    ))
                })?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--include"])? {
                raw.include = Some(val);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--exclude"])? {
                raw.exclude = Some(val);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--min-pages"])? {
                raw.min_pages = Some(parse_min_usize(&val, "--min-pages", 1)?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--start-index"])? {
                raw.start_index = Some(parse_min_usize(&val, "--start-index", 0)?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--prefix-width"])? {
                raw.prefix_width = Some(parse_min_usize(&val, "--prefix-width", 1)?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--format"])? {
                raw.format = Some(parse_format(&val)?);
                continue;
            }
            if let Some(val) = match_opt(tokens, &mut idx, tok, &["--log-file"])? {
                raw.log_file = Some(PathBuf::from(val));
                continue;
            }

            if tok.starts_with('-') && tok != "-" {
                return Err(AppError::Usage(format!(
                    "unrecognized option '{tok}' (try '--help')"
                )));
            }
        }

        if raw.input_file.is_some() {
            return Err(AppError::Usage(format!(
                "unexpected extra positional argument '{tok}'"
            )));
        }
        raw.input_file = Some(PathBuf::from(tok));
    }

    let Some(input_file) = raw.input_file.take() else {
        return Err(AppError::Usage(
            "missing required argument <INPUT_FILE> (try '--help')".to_string(),
        ));
    };

    finalize_split_action(input_file, raw)
}

fn finalize_split_action(input_file: PathBuf, raw: RawSplitFlags) -> Result<CliAction, AppError> {
    let file_cfg = match &raw.config_path {
        Some(cfg_path) => FileConfig::load(cfg_path)?,
        None => FileConfig::default(),
    };

    // Precedence: CLI flags > Config file > Built-in defaults
    let output_dir = raw
        .output_dir
        .or_else(|| file_cfg.output_dir.map(PathBuf::from));
    let max_depth = raw.max_depth.or(file_cfg.max_depth).unwrap_or(1);
    let all_depths = raw.all_depths.or(file_cfg.all_depths).unwrap_or(false);
    let same_page = raw
        .same_page
        .or(file_cfg.same_page)
        .unwrap_or(SamePagePolicy::Shallowest);
    let include_unindexed = raw
        .include_unindexed
        .or(file_cfg.include_unindexed)
        .unwrap_or(false);
    let front_matter = raw
        .front_matter
        .or(file_cfg.front_matter)
        .unwrap_or(MatterPolicy::Keep);
    let back_matter = raw
        .back_matter
        .or(file_cfg.back_matter)
        .unwrap_or(MatterPolicy::Keep);
    let ignore_case = raw.ignore_case.or(file_cfg.ignore_case).unwrap_or(false);

    let include_pat = raw.include.or(file_cfg.include);
    let exclude_pat = raw.exclude.or(file_cfg.exclude);
    let include_regex = match include_pat {
        Some(p) => Some(Regex::compile(&p, ignore_case)?),
        None => None,
    };
    let exclude_regex = match exclude_pat {
        Some(p) => Some(Regex::compile(&p, ignore_case)?),
        None => None,
    };

    let min_pages = raw.min_pages.or(file_cfg.min_pages).unwrap_or(1);
    let start_index = raw.start_index.or(file_cfg.start_index).unwrap_or(0);
    let prefix_width = raw.prefix_width.or(file_cfg.prefix_width);
    let no_clobber = raw.no_clobber.or(file_cfg.no_clobber).unwrap_or(false);
    let preserve_metadata = raw
        .preserve_metadata
        .or(file_cfg.preserve_metadata)
        .unwrap_or(true);

    let format = match raw.format {
        Some(f) => f,
        None => match file_cfg.format {
            Some(s) => parse_format(&s)?,
            None => OutputFormat::Text,
        },
    };

    let options = SplitOptions {
        max_depth,
        all_depths,
        same_page,
        include_unindexed,
        front_matter,
        back_matter,
        include_regex,
        exclude_regex,
        min_pages,
        start_index,
        prefix_width,
        no_clobber,
        preserve_metadata,
        dry_run: raw.dry_run,
        format,
        quiet: raw.quiet,
        verbose: raw.verbose,
    };

    Ok(CliAction::Split {
        input_file,
        output_dir,
        log_file: raw.log_file,
        options,
    })
}

fn next_val<'a>(tokens: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, AppError> {
    let val = tokens.get(*idx).ok_or_else(|| {
        AppError::Usage(format!("option '{flag}' requires a value (try '--help')"))
    })?;
    *idx += 1;
    Ok(val.as_str())
}

fn match_opt(
    tokens: &[String],
    idx: &mut usize,
    tok: &str,
    names: &[&str],
) -> Result<Option<String>, AppError> {
    for &name in names {
        if tok == name {
            return Ok(Some(next_val(tokens, idx, tok)?.to_string()));
        }
        if let Some(rest) = tok.strip_prefix(name) {
            if let Some(val) = rest.strip_prefix('=') {
                return Ok(Some(val.to_string()));
            }
        }
    }
    Ok(None)
}

fn parse_min_usize(raw: &str, flag: &str, min_val: usize) -> Result<usize, AppError> {
    let parsed = raw
        .parse::<isize>()
        .map_err(|_| AppError::Usage(format!("invalid integer value '{raw}' for '{flag}'")))?;
    let min_i = isize::try_from(min_val).unwrap_or(0);
    if parsed < min_i {
        return Err(AppError::Usage(format!(
            "'{flag}' must be >= {min_val} (got {parsed})"
        )));
    }
    usize::try_from(parsed).map_err(|_| AppError::Usage(format!("invalid '{flag}' value '{raw}'")))
}

fn parse_format(raw: &str) -> Result<OutputFormat, AppError> {
    OutputFormat::parse(raw).ok_or_else(|| {
        AppError::Usage(format!(
            "invalid '--format' value '{raw}' (expected 'text' or 'json')"
        ))
    })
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
            let _ = writeln!(stdout, "pdf-chapters {}", env!("CARGO_PKG_VERSION"));
            ExitStatus::Ok
        }
        CliAction::Completions(shell) => {
            let _ = write!(stdout, "{}", render_completions(shell));
            ExitStatus::Ok
        }
        CliAction::Inspect {
            input_file,
            max_depth,
            format,
        } => {
            if !input_file.exists() {
                let _ = writeln!(
                    stderr,
                    "Error: Input file '{}' not found.",
                    input_file.display()
                );
                return ExitStatus::InputPdf;
            }
            match inspect_document(&input_file, max_depth, format, stdout) {
                Ok(()) => ExitStatus::Ok,
                Err(err) => {
                    let _ = writeln!(stderr, "Error: {err}");
                    err.exit_status()
                }
            }
        }
        CliAction::Split {
            input_file,
            output_dir,
            log_file,
            options,
        } => execute_split(
            &input_file,
            output_dir,
            log_file.as_deref(),
            &options,
            stdout,
            stderr,
        ),
    }
}

fn execute_split<WOut: Write, WErr: Write>(
    input_path: &Path,
    output_dir: Option<PathBuf>,
    log_file: Option<&Path>,
    options: &SplitOptions,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> ExitStatus {
    if !input_path.exists() {
        let msg = format!("Input file '{}' not found.", input_path.display());
        if options.format == OutputFormat::Json {
            let _ = writeln!(
                stdout,
                "{{\"error\": \"{}\", \"exit_code\": {}}}",
                json_escape(&msg),
                ExitStatus::InputPdf.code()
            );
        }
        let _ = writeln!(stderr, "Error: {msg}");
        return ExitStatus::InputPdf;
    }

    let mut logger = match RunLogger::new(options.verbose, log_file) {
        Ok(l) => l,
        Err(err) => {
            let _ = writeln!(stderr, "Error: {err}");
            return err.exit_status();
        }
    };

    let resolved_output = output_dir.unwrap_or_else(|| default_output_dir(input_path));

    if options.format == OutputFormat::Text && !options.quiet {
        let _ = writeln!(stdout, "Input File: {}", input_path.display());
        let _ = writeln!(stdout, "Output Directory: {}", resolved_output.display());
        if options.all_depths {
            let _ = writeln!(stdout, "Max Depth: all");
        } else {
            let _ = writeln!(stdout, "Max Depth: {}", options.max_depth);
        }
        if options.dry_run {
            let _ = writeln!(stdout, "Dry Run: enabled");
        }
    }

    let splitter = PdfSplitter::new(input_path, &resolved_output);
    match splitter.split(options, stdout, stderr, &mut logger) {
        Ok(_) => ExitStatus::Ok,
        Err(err) => {
            if options.format == OutputFormat::Json {
                let _ = writeln!(
                    stdout,
                    "{{\"error\": \"{}\", \"exit_code\": {}}}",
                    json_escape(&err.to_string()),
                    err.exit_status().code()
                );
            }
            if !matches!(err, AppError::NoSections(_)) || options.verbose {
                let _ = writeln!(stderr, "Error: {err}");
            }
            err.exit_status()
        }
    }
}

/// Generates shell completion script for `shell`.
#[must_use]
pub fn render_completions(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => {
            r#"_pdf_chapters() {
    local cur prev opts
    COMPREPLY=()
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    opts="split inspect completions -o --output -d --max-depth --all-depths --same-page --include-unindexed --front-matter --back-matter --include --exclude -i --ignore-case --min-pages --start-index --prefix-width --no-clobber --overwrite --preserve-metadata --no-metadata --dry-run --format -c --config -q --quiet -v --verbose --log-file -h --help -V --version"
    case "${prev}" in
        --same-page) COMPREPLY=( $(compgen -W "shallowest deepest" -- "${cur}") ); return 0 ;;
        --front-matter|--back-matter) COMPREPLY=( $(compgen -W "keep skip" -- "${cur}") ); return 0 ;;
        --format) COMPREPLY=( $(compgen -W "text json" -- "${cur}") ); return 0 ;;
        completions) COMPREPLY=( $(compgen -W "bash zsh fish powershell" -- "${cur}") ); return 0 ;;
    esac
    if [[ "${cur}" == -* ]]; then
        COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
        return 0
    fi
    COMPREPLY=( $(compgen -f -- "${cur}") )
}
complete -F _pdf_chapters pdf-chapters
"#
        }
        Shell::Zsh => {
            r#"#compdef pdf-chapters
_pdf_chapters() {
    _arguments \
        '(-o --output)'{-o,--output}'[Output directory]:directory:_files -/' \
        '(-d --max-depth)'{-d,--max-depth}'[Maximum outline depth]:depth:' \
        '--all-depths[Process all outline depths]' \
        '--same-page[Same-page conflict policy]:policy:(shallowest deepest)' \
        '--include-unindexed[Include pages before first bookmark]' \
        '--front-matter[Front-matter policy]:policy:(keep skip)' \
        '--back-matter[Back-matter policy]:policy:(keep skip)' \
        '--include[Include regex]:regex:' \
        '--exclude[Exclude regex]:regex:' \
        '(-i --ignore-case)'{-i,--ignore-case}'[Case-insensitive regex]' \
        '--min-pages[Minimum pages per section]:pages:' \
        '--start-index[Starting numeric prefix]:index:' \
        '--prefix-width[Zero-padded prefix width]:width:' \
        '--no-clobber[Do not overwrite existing files]' \
        '--overwrite[Allow overwriting existing files]' \
        '--preserve-metadata[Preserve PDF metadata]' \
        '--no-metadata[Omit PDF metadata]' \
        '--dry-run[Preview without writing files]' \
        '--format[Output format]:format:(text json)' \
        '(-c --config)'{-c,--config}'[Configuration file]:config:_files' \
        '(-q --quiet)'{-q,--quiet}'[Quiet mode]' \
        '(-v --verbose)'{-v,--verbose}'[Verbose diagnostics]' \
        '--log-file[Log file path]:file:_files' \
        '(-h --help)'{-h,--help}'[Show help]' \
        '(-V --version)'{-V,--version}'[Show version]' \
        '*:input PDF:_files -g "*.pdf"'
}
_pdf_chapters "$@"
"#
        }
        Shell::Fish => {
            r#"complete -c pdf-chapters -s o -l output -r -d "Output directory"
complete -c pdf-chapters -s d -l max-depth -r -d "Maximum outline depth"
complete -c pdf-chapters -l all-depths -d "Process all outline depths"
complete -c pdf-chapters -l same-page -r -a "shallowest deepest" -d "Same-page conflict policy"
complete -c pdf-chapters -l include-unindexed -d "Emit pages before first bookmark"
complete -c pdf-chapters -l front-matter -r -a "keep skip" -d "Front-matter policy"
complete -c pdf-chapters -l back-matter -r -a "keep skip" -d "Back-matter policy"
complete -c pdf-chapters -l include -r -d "Include title regex"
complete -c pdf-chapters -l exclude -r -d "Exclude title regex"
complete -c pdf-chapters -s i -l ignore-case -d "Case-insensitive regex"
complete -c pdf-chapters -l min-pages -r -d "Minimum pages per section"
complete -c pdf-chapters -l start-index -r -d "Starting numeric prefix"
complete -c pdf-chapters -l prefix-width -r -d "Zero-padded prefix width"
complete -c pdf-chapters -l no-clobber -d "Do not overwrite existing files"
complete -c pdf-chapters -l overwrite -d "Allow overwriting existing files"
complete -c pdf-chapters -l preserve-metadata -d "Preserve PDF metadata"
complete -c pdf-chapters -l no-metadata -d "Omit PDF metadata"
complete -c pdf-chapters -l dry-run -d "Preview planned split"
complete -c pdf-chapters -l format -r -a "text json" -d "Output format"
complete -c pdf-chapters -s c -l config -r -d "Configuration file"
complete -c pdf-chapters -s q -l quiet -d "Suppress non-error output"
complete -c pdf-chapters -s v -l verbose -d "Verbose diagnostics"
complete -c pdf-chapters -l log-file -r -d "Append logs to file"
complete -c pdf-chapters -s h -l help -d "Show help"
complete -c pdf-chapters -s V -l version -d "Show version"
"#
        }
        Shell::PowerShell => {
            r#"Register-ArgumentCompleter -Native -CommandName pdf-chapters -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)
    $flags = @('split','inspect','completions','-o','--output','-d','--max-depth','--all-depths','--same-page','--include-unindexed','--front-matter','--back-matter','--include','--exclude','-i','--ignore-case','--min-pages','--start-index','--prefix-width','--no-clobber','--overwrite','--preserve-metadata','--no-metadata','--dry-run','--format','-c','--config','-q','--quiet','-v','--verbose','--log-file','-h','--help','-V','--version')
    $flags | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }
}
"#
        }
    }
}
