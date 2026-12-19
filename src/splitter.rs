//! Core outline conflict resolution, two-phase boundary-preserving section planning,
//! document inspection, JSON/Text reporting, and atomic PDF splitting engine.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::matter::{classify_sections, MatterPolicy, SectionKind};
use crate::pdf::document::{OutlineItem, PdfDocument, PdfMetadata};
use crate::pdf::writer::{write_page_range_atomic, WriteOptions};
use crate::regex_lite::Regex;
use crate::sanitize::sanitize_filename;
use crate::verify::verify_plan_invariants;

/// Conflict resolution policy when multiple outline items target the exact same start page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SamePagePolicy {
    /// Keep the shallowest (highest-level) item, breaking ties by document order (Python parity).
    #[default]
    Shallowest,
    /// Keep the deepest (most specific child within `max_depth`), breaking ties by last child on that page
    /// or first deepest child (ideal when `Part I` and `Chapter 1` start on the same page).
    Deepest,
}

impl SamePagePolicy {
    /// Parses `"shallowest"` or `"deepest"` (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shallowest" => Some(Self::Shallowest),
            "deepest" => Some(Self::Deepest),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shallowest => "shallowest",
            Self::Deepest => "deepest",
        }
    }
}

/// Output format for console reporting (`--format text|json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

impl OutputFormat {
    /// Parses `"text"` or `"json"` (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

/// Structural bookmark split point after depth filtering and same-page conflict resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBookmark {
    pub title: String,
    pub start_page: usize,
    pub depth: usize,
    pub is_unindexed_prefix: bool,
}

/// Planned output section for either `--dry-run` preview or PDF extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionPlan {
    pub index: usize,
    pub title: String,
    /// 0-based inclusive start page index.
    pub start_page: usize,
    /// 0-based exclusive end page index (`[start_page, end_page)`).
    pub end_page: usize,
    pub depth: usize,
    pub kind: SectionKind,
    pub is_unindexed_prefix: bool,
    pub output_filename: String,
    pub output_path: PathBuf,
    pub skip_reason: Option<String>,
}

impl SectionPlan {
    /// Number of pages in this section (`0` if skipped for invalid range).
    #[must_use]
    pub const fn page_count(&self) -> usize {
        self.end_page.saturating_sub(self.start_page)
    }

    /// Returns `true` when this section will be written to disk.
    #[must_use]
    pub const fn is_writable(&self) -> bool {
        self.skip_reason.is_none()
    }
}

/// Complete configuration governing a split operation.
#[derive(Debug, Clone)]
pub struct SplitOptions {
    pub max_depth: usize,
    pub all_depths: bool,
    pub same_page: SamePagePolicy,
    pub include_unindexed: bool,
    pub front_matter: MatterPolicy,
    pub back_matter: MatterPolicy,
    pub include_regex: Option<Regex>,
    pub exclude_regex: Option<Regex>,
    pub min_pages: usize,
    pub start_index: usize,
    pub prefix_width: Option<usize>,
    pub no_clobber: bool,
    pub preserve_metadata: bool,
    pub dry_run: bool,
    pub format: OutputFormat,
    pub quiet: bool,
    pub verbose: bool,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self {
            max_depth: 1,
            all_depths: false,
            same_page: SamePagePolicy::Shallowest,
            include_unindexed: false,
            front_matter: MatterPolicy::Keep,
            back_matter: MatterPolicy::Keep,
            include_regex: None,
            exclude_regex: None,
            min_pages: 1,
            start_index: 0,
            prefix_width: None,
            no_clobber: false,
            preserve_metadata: true,
            dry_run: false,
            format: OutputFormat::Text,
            quiet: false,
            verbose: false,
        }
    }
}

/// Structured summary returned by [`PdfSplitter::split`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitSummary {
    pub input_file: PathBuf,
    pub output_dir: PathBuf,
    pub total_pages: usize,
    pub dry_run: bool,
    pub plans: Vec<SectionPlan>,
    pub written_count: usize,
    pub skipped_count: usize,
}

/// Computes the default output directory `<parent>/<stem>_split` matching Python's behavior.
#[must_use]
pub fn default_output_dir(input_path: &Path) -> PathBuf {
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let folder_name = format!("{stem}_split");
    match input_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(folder_name),
        _ => PathBuf::from(folder_name),
    }
}

/// Phase 1 of planning: filters raw outline items by structural depth, validates `page < total_pages`,
/// sorts monotonically by `page`, and resolves same-page conflicts according to `same_page`.
#[must_use]
pub fn resolve_structural_sections(
    raw_items: &[OutlineItem],
    max_depth: usize,
    all_depths: bool,
    same_page: SamePagePolicy,
    include_unindexed: bool,
    total_pages: usize,
) -> Vec<ResolvedBookmark> {
    let depth_limit = if all_depths { usize::MAX } else { max_depth };

    let mut eligible: Vec<(usize, ResolvedBookmark)> = raw_items
        .iter()
        .enumerate()
        .filter_map(|(doc_order, item)| {
            let page = item.page?;
            if item.depth < depth_limit && page < total_pages {
                Some((
                    doc_order,
                    ResolvedBookmark {
                        title: item.title.clone(),
                        start_page: page,
                        depth: item.depth,
                        is_unindexed_prefix: false,
                    },
                ))
            } else {
                None
            }
        })
        .collect();

    match same_page {
        SamePagePolicy::Shallowest => {
            eligible.sort_by_key(|(order, b)| (b.start_page, b.depth, *order));
        }
        SamePagePolicy::Deepest => {
            // Prefer largest depth (`Reverse(b.depth)`), breaking ties by earliest document order at that depth.
            eligible.sort_by_key(|(order, b)| (b.start_page, std::cmp::Reverse(b.depth), *order));
        }
    }

    let mut unique = Vec::with_capacity(eligible.len() + 1);
    let mut last_page: Option<usize> = None;
    for (_order, item) in eligible {
        if last_page != Some(item.start_page) {
            last_page = Some(item.start_page);
            unique.push(item);
        }
    }

    if include_unindexed {
        if let Some(first) = unique.first() {
            if first.start_page > 0 {
                unique.insert(
                    0,
                    ResolvedBookmark {
                        title: String::from("Front Matter"),
                        start_page: 0,
                        depth: 0,
                        is_unindexed_prefix: true,
                    },
                );
            }
        }
    }

    unique
}

/// Complete two-phase planner:
/// 1. Establishes structural `[start_page, end_page)` intervals from depth-eligible bookmarks.
/// 2. Evaluates content selection filters (`front_matter`, `back_matter`, `include_regex`,
///    `exclude_regex`, `min_pages`) as `skip_reason` annotations **without altering** neighboring
///    chapter page boundaries.
#[must_use]
pub fn plan_document_sections(
    raw_items: &[OutlineItem],
    total_pages: usize,
    output_dir: &Path,
    options: &SplitOptions,
) -> Vec<SectionPlan> {
    let structural = resolve_structural_sections(
        raw_items,
        options.max_depth,
        options.all_depths,
        options.same_page,
        options.include_unindexed,
        total_pages,
    );
    if structural.is_empty() {
        return Vec::new();
    }

    let classify_inputs: Vec<(&str, bool)> = structural
        .iter()
        .map(|s| (s.title.as_str(), s.is_unindexed_prefix))
        .collect();
    let kinds = classify_sections(&classify_inputs);

    let max_idx = options
        .start_index
        .saturating_add(structural.len().saturating_sub(1));
    let auto_width = decimal_width(max_idx).max(2);
    let width = options.prefix_width.unwrap_or(auto_width).max(auto_width);

    let mut used_names: HashSet<String> = HashSet::with_capacity(structural.len());
    let mut plans = Vec::with_capacity(structural.len());

    for (i, sec) in structural.iter().enumerate() {
        let end_page = if i + 1 < structural.len() {
            structural[i + 1].start_page
        } else {
            total_pages
        };
        let kind = kinds[i];

        let skip_reason = evaluate_skip_reason(sec, end_page, kind, options);

        let file_index = options.start_index + i;
        let stem = sanitize_filename(&sec.title);
        let mut candidate = format!("{file_index:0width$}_{stem}.pdf");
        let mut dup = 2usize;
        while !used_names.insert(candidate.clone()) {
            candidate = format!("{file_index:0width$}_{stem}_{dup}.pdf");
            dup += 1;
        }

        let output_path = output_dir.join(&candidate);
        plans.push(SectionPlan {
            index: file_index,
            title: sec.title.clone(),
            start_page: sec.start_page,
            end_page,
            depth: sec.depth,
            kind,
            is_unindexed_prefix: sec.is_unindexed_prefix,
            output_filename: candidate,
            output_path,
            skip_reason,
        });
    }

    plans
}

fn evaluate_skip_reason(
    sec: &ResolvedBookmark,
    end_page: usize,
    kind: SectionKind,
    options: &SplitOptions,
) -> Option<String> {
    if sec.start_page >= end_page {
        return Some("empty or invalid page range".to_string());
    }
    let page_span = end_page - sec.start_page;
    if page_span < options.min_pages {
        return Some(format!(
            "fewer than minimum pages ({page_span} < {})",
            options.min_pages
        ));
    }
    if kind == SectionKind::FrontMatter
        && options.front_matter == MatterPolicy::Skip
        && !sec.is_unindexed_prefix
    {
        return Some("excluded by front-matter policy (skip)".to_string());
    }
    if kind == SectionKind::BackMatter && options.back_matter == MatterPolicy::Skip {
        return Some("excluded by back-matter policy (skip)".to_string());
    }
    // `--exclude` takes strict priority over `--include` (see `docs/cli-requirements.md` §3.2).
    if let Some(ex) = &options.exclude_regex {
        if ex.is_match(&sec.title) {
            return Some(format!("matched exclude regex '{}'", ex.as_str()));
        }
    }
    if let Some(inc) = &options.include_regex {
        if !inc.is_match(&sec.title) {
            return Some(format!("did not match include regex '{}'", inc.as_str()));
        }
    }
    None
}

const fn decimal_width(mut n: usize) -> usize {
    let mut digits = 1;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

/// Logger helper that optionally tees diagnostic lines to `--log-file` and `stderr` (`--verbose`).
pub struct RunLogger {
    verbose: bool,
    file: Option<fs::File>,
}

impl RunLogger {
    pub fn new(verbose: bool, log_path: Option<&Path>) -> Result<Self, AppError> {
        let file = match log_path {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    if !parent.as_os_str().is_empty() && !parent.exists() {
                        fs::create_dir_all(parent)
                            .map_err(|e| AppError::output_io(&parent.display().to_string(), &e))?;
                    }
                }
                let f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .map_err(|e| AppError::output_io(&p.display().to_string(), &e))?;
                Some(f)
            }
            None => None,
        };
        Ok(Self { verbose, file })
    }

    pub fn info<WErr: Write>(&mut self, stderr: &mut WErr, msg: &str) {
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "[INFO] {msg}");
        }
        if self.verbose {
            let _ = writeln!(stderr, "[verbose] {msg}");
        }
    }
}

/// High-level PDF splitter coordinating document reading, planning, formal verification, and writing.
pub struct PdfSplitter {
    pdf_path: PathBuf,
    output_dir: PathBuf,
}

impl PdfSplitter {
    #[must_use]
    pub fn new(pdf_path: impl Into<PathBuf>, output_dir: impl Into<PathBuf>) -> Self {
        Self {
            pdf_path: pdf_path.into(),
            output_dir: output_dir.into(),
        }
    }

    /// Executes the split workflow.
    pub fn split<WOut: Write, WErr: Write>(
        &self,
        options: &SplitOptions,
        stdout: &mut WOut,
        stderr: &mut WErr,
        logger: &mut RunLogger,
    ) -> Result<SplitSummary, AppError> {
        logger.info(
            stderr,
            &format!("opening PDF '{}'", self.pdf_path.display()),
        );
        let doc = PdfDocument::open(&self.pdf_path)?;
        let total_pages = doc.page_count();
        let raw_outline = doc.outlines()?;
        logger.info(
            stderr,
            &format!(
                "loaded PDF: {total_pages} pages, {} raw outline entries",
                raw_outline.len()
            ),
        );

        if raw_outline.is_empty() {
            if options.format == OutputFormat::Text && !options.quiet {
                let _ = writeln!(stdout, "No outline found. Cannot split by chapters.");
            }
            return Err(AppError::NoSections(
                "PDF contains no outline (bookmarks); cannot split by chapters".to_string(),
            ));
        }

        let plans = plan_document_sections(&raw_outline, total_pages, &self.output_dir, options);
        // Runtime Design-by-Contract postcondition verification (`I1`–`I7`)!
        if let Err(violation) = verify_plan_invariants(&plans, total_pages, options) {
            return Err(AppError::InputPdf(format!(
                "internal formal invariant violation: {violation}"
            )));
        }

        let writable_count = plans.iter().filter(|p| p.is_writable()).count();
        let skipped_count = plans.len() - writable_count;

        if writable_count == 0 {
            if options.format == OutputFormat::Text && !options.quiet {
                let _ = writeln!(stdout, "No sections found after filtering.");
            }
            return Err(AppError::NoSections(
                "zero writable sections remain after applying filters".to_string(),
            ));
        }

        let summary = SplitSummary {
            input_file: self.pdf_path.clone(),
            output_dir: self.output_dir.clone(),
            total_pages,
            dry_run: options.dry_run,
            plans,
            written_count: writable_count,
            skipped_count,
        };

        if options.dry_run {
            logger.info(
                stderr,
                &format!("dry-run complete: {writable_count} writable, {skipped_count} skipped"),
            );
            match options.format {
                OutputFormat::Text => {
                    if !options.quiet {
                        self.print_dry_run_text(&summary.plans, stdout);
                    }
                }
                OutputFormat::Json => {
                    let _ = writeln!(stdout, "{}", render_split_summary_json(&summary));
                }
            }
            return Ok(summary);
        }

        // Pre-flight `--no-clobber` check before mutating any file on disk!
        if options.no_clobber {
            for plan in &summary.plans {
                if plan.is_writable() && plan.output_path.exists() {
                    return Err(AppError::OutputIo(format!(
                        "refusing to overwrite existing file '{}' (--no-clobber is active)",
                        plan.output_path.display()
                    )));
                }
            }
        }

        if !self.output_dir.exists() {
            fs::create_dir_all(&self.output_dir)
                .map_err(|e| AppError::output_io(&self.output_dir.display().to_string(), &e))?;
            if options.format == OutputFormat::Text && !options.quiet {
                let _ = writeln!(
                    stdout,
                    "Created output directory: {}",
                    self.output_dir.display()
                );
            }
        }

        if options.format == OutputFormat::Text && !options.quiet {
            let _ = writeln!(
                stdout,
                "Found {} sections. Starting split...",
                summary.plans.len()
            );
        }

        for plan in &summary.plans {
            if let Some(reason) = &plan.skip_reason {
                logger.info(stderr, &format!("skipping '{}': {reason}", plan.title));
                if options.format == OutputFormat::Text && !options.quiet {
                    let _ = writeln!(
                        stdout,
                        "Skipping section: {} (Pages {}-{}) Reason: {}",
                        plan.title, plan.start_page, plan.end_page, reason
                    );
                }
                continue;
            }

            let write_opts = WriteOptions {
                preserve_metadata: options.preserve_metadata,
                section_title: Some(plan.title.clone()),
            };
            write_page_range_atomic(
                &doc,
                plan.start_page,
                plan.end_page,
                &plan.output_path,
                &write_opts,
            )?;
            logger.info(
                stderr,
                &format!(
                    "wrote '{}' (pages {}-{})",
                    plan.output_path.display(),
                    plan.start_page + 1,
                    plan.end_page
                ),
            );

            if options.format == OutputFormat::Text && !options.quiet {
                let _ = writeln!(
                    stdout,
                    "Saved: {} (Pages {}-{})",
                    plan.output_filename,
                    plan.start_page + 1,
                    plan.end_page
                );
            }
        }

        if options.format == OutputFormat::Text && !options.quiet {
            let _ = writeln!(stdout, "Split complete.");
        } else if options.format == OutputFormat::Json {
            let _ = writeln!(stdout, "{}", render_split_summary_json(&summary));
        }

        Ok(summary)
    }

    fn print_dry_run_text<W: Write>(&self, plans: &[SectionPlan], out: &mut W) {
        let writable_count = plans.iter().filter(|p| p.is_writable()).count();
        let skipped_count = plans.len() - writable_count;

        let _ = writeln!(
            out,
            "Dry run: {} files would be written to {}.",
            writable_count,
            self.output_dir.display()
        );
        if skipped_count > 0 {
            let _ = writeln!(out, "Skipped sections: {skipped_count}");
        }

        for plan in plans {
            let page_range = format!("{}-{}", plan.start_page + 1, plan.end_page);
            if let Some(reason) = &plan.skip_reason {
                let _ = writeln!(
                    out,
                    "Skip: {} (Pages {}) Reason: {}",
                    plan.title, page_range, reason
                );
            } else {
                let _ = writeln!(
                    out,
                    "Would save: {} (Title: {}, Pages {})",
                    plan.output_filename, plan.title, page_range
                );
            }
        }
    }
}

/// Inspects a PDF's metadata, total page count, and outline hierarchy (`pdf-splitter inspect`).
pub fn inspect_document<W: Write>(
    input_path: &Path,
    max_depth: Option<usize>,
    format: OutputFormat,
    out: &mut W,
) -> Result<(), AppError> {
    let doc = PdfDocument::open(input_path)?;
    let total_pages = doc.page_count();
    let meta = doc.metadata();
    let outlines = doc.outlines()?;

    let filtered: Vec<&OutlineItem> = outlines
        .iter()
        .filter(|i| max_depth.is_none_or(|d| i.depth < d))
        .collect();

    let classify_in: Vec<(&str, bool)> =
        filtered.iter().map(|i| (i.title.as_str(), false)).collect();
    let kinds = classify_sections(&classify_in);

    match format {
        OutputFormat::Text => {
            let _ = writeln!(out, "File: {}", input_path.display());
            let _ = writeln!(out, "Pages: {total_pages}");
            if let Some(t) = &meta.title {
                let _ = writeln!(out, "Title: {t}");
            }
            if let Some(a) = &meta.author {
                let _ = writeln!(out, "Author: {a}");
            }
            let _ = writeln!(out, "Outline Entries: {}", filtered.len());
            for (idx, item) in filtered.iter().enumerate() {
                let indent = "  ".repeat(item.depth);
                let page_disp = item
                    .page
                    .map_or_else(|| "unresolved".to_string(), |p| format!("p.{}", p + 1));
                let kind_tag = match kinds[idx] {
                    SectionKind::FrontMatter => " [front-matter]",
                    SectionKind::Body => "",
                    SectionKind::BackMatter => " [back-matter]",
                };
                let _ = writeln!(
                    out,
                    "{indent}- [d={}] {} ({page_disp}){kind_tag}",
                    item.depth + 1,
                    item.title
                );
            }
        }
        OutputFormat::Json => {
            let _ = writeln!(
                out,
                "{}",
                render_inspect_json(input_path, total_pages, &meta, &filtered, &kinds)
            );
        }
    }

    Ok(())
}

/// Renders [`SplitSummary`] as standards-compliant JSON without external crates.
#[must_use]
pub fn render_split_summary_json(summary: &SplitSummary) -> String {
    let mut s = String::with_capacity(512 + summary.plans.len() * 192);
    s.push_str("{\n");
    let _ = writeln!(
        s,
        "  \"input_file\": \"{}\",",
        json_escape(&summary.input_file.display().to_string())
    );
    let _ = writeln!(
        s,
        "  \"output_dir\": \"{}\",",
        json_escape(&summary.output_dir.display().to_string())
    );
    let _ = writeln!(s, "  \"total_pages\": {},", summary.total_pages);
    let _ = writeln!(s, "  \"dry_run\": {},", summary.dry_run);
    let _ = writeln!(s, "  \"written_count\": {},", summary.written_count);
    let _ = writeln!(s, "  \"skipped_count\": {},", summary.skipped_count);
    s.push_str("  \"sections\": [");
    for (idx, p) in summary.plans.iter().enumerate() {
        if idx > 0 {
            s.push(',');
        }
        s.push_str("\n    {\n");
        let _ = writeln!(s, "      \"index\": {},", p.index);
        let _ = writeln!(s, "      \"title\": \"{}\",", json_escape(&p.title));
        let _ = writeln!(s, "      \"depth\": {},", p.depth + 1);
        let _ = writeln!(s, "      \"kind\": \"{}\",", p.kind.as_str());
        let _ = writeln!(s, "      \"start_page\": {},", p.start_page + 1);
        let _ = writeln!(s, "      \"end_page\": {},", p.end_page);
        let _ = writeln!(s, "      \"page_count\": {},", p.page_count());
        let _ = writeln!(
            s,
            "      \"output_filename\": \"{}\",",
            json_escape(&p.output_filename)
        );
        let _ = writeln!(s, "      \"writable\": {},", p.is_writable());
        match &p.skip_reason {
            Some(r) => {
                let _ = writeln!(s, "      \"skip_reason\": \"{}\"", json_escape(r));
            }
            None => s.push_str("      \"skip_reason\": null\n"),
        }
        s.push_str("    }");
    }
    if !summary.plans.is_empty() {
        s.push('\n');
        s.push_str("  ");
    }
    s.push_str("]\n}");
    s
}

fn render_inspect_json(
    input_path: &Path,
    total_pages: usize,
    meta: &PdfMetadata,
    items: &[&OutlineItem],
    kinds: &[SectionKind],
) -> String {
    let mut s = String::with_capacity(512 + items.len() * 128);
    s.push_str("{\n");
    let _ = writeln!(
        s,
        "  \"input_file\": \"{}\",",
        json_escape(&input_path.display().to_string())
    );
    let _ = writeln!(s, "  \"total_pages\": {total_pages},");
    let _ = writeln!(s, "  \"title\": {},", json_opt_str(meta.title.as_deref()));
    let _ = writeln!(s, "  \"author\": {},", json_opt_str(meta.author.as_deref()));
    s.push_str("  \"outline\": [");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            s.push(',');
        }
        s.push_str("\n    { ");
        let _ = write!(
            s,
            "\"title\": \"{}\", \"depth\": {}, \"page\": {}, \"kind\": \"{}\" ",
            json_escape(&item.title),
            item.depth + 1,
            item.page
                .map_or_else(|| "null".to_string(), |p| (p + 1).to_string()),
            kinds[idx].as_str()
        );
        s.push('}');
    }
    if !items.is_empty() {
        s.push('\n');
        s.push_str("  ");
    }
    s.push_str("]\n}");
    s
}

fn json_opt_str(opt: Option<&str>) -> String {
    match opt {
        Some(v) => format!("\"{}\"", json_escape(v)),
        None => "null".to_string(),
    }
}

#[must_use]
pub fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            other => out.push(other),
        }
    }
    out
}
