//! Core outline conflict resolution, section range planning, and PDF splitting engine.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::pdf::document::{OutlineItem, PdfDocument};
use crate::pdf::writer::{write_page_range_atomic, WriteOptions};
use crate::sanitize::sanitize_filename;

/// Resolved bookmark split point after depth filtering and same-page conflict resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBookmark {
    pub title: String,
    pub start_page: usize,
    pub depth: usize,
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

/// Options controlling Phase 1 splitting (extended in Phase 2 with filtering and policies).
#[derive(Debug, Clone)]
pub struct SplitOptions {
    pub max_depth: usize,
    pub dry_run: bool,
    pub preserve_metadata: bool,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self {
            max_depth: 1,
            dry_run: false,
            preserve_metadata: true,
        }
    }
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

/// Resolves raw outline items by filtering to `depth < max_depth`, sorting stably by
/// `(page, depth)`, and keeping the shallowest item per distinct target page.
#[must_use]
pub fn process_outline_sections(
    raw_items: &[OutlineItem],
    max_depth: usize,
    total_pages: usize,
) -> Vec<ResolvedBookmark> {
    let mut filtered: Vec<ResolvedBookmark> = raw_items
        .iter()
        .filter_map(|item| {
            let page = item.page?;
            if item.depth < max_depth && page < total_pages {
                Some(ResolvedBookmark {
                    title: item.title.clone(),
                    start_page: page,
                    depth: item.depth,
                })
            } else {
                None
            }
        })
        .collect();

    // Stable sort guarantees document-order tie-breaking for identical `(page, depth)`.
    filtered.sort_by_key(|b| (b.start_page, b.depth));

    let mut unique = Vec::with_capacity(filtered.len());
    let mut last_page: Option<usize> = None;
    for item in filtered {
        if last_page != Some(item.start_page) {
            last_page = Some(item.start_page);
            unique.push(item);
        }
    }
    unique
}

/// Builds sequential `[start_page, end_page)` section plans with collision-free filenames.
#[must_use]
pub fn build_section_plans(
    sections: &[ResolvedBookmark],
    total_pages: usize,
    output_dir: &Path,
) -> Vec<SectionPlan> {
    let width = decimal_width(sections.len().saturating_sub(1)).max(2);
    let mut used_names: HashSet<String> = HashSet::with_capacity(sections.len());
    let mut plans = Vec::with_capacity(sections.len());

    for (i, sec) in sections.iter().enumerate() {
        let end_page = if i + 1 < sections.len() {
            sections[i + 1].start_page
        } else {
            total_pages
        };

        let skip_reason = if sec.start_page >= end_page {
            Some("empty or invalid page range".to_string())
        } else {
            None
        };

        let stem = sanitize_filename(&sec.title);
        let mut candidate = format!("{i:0width$}_{stem}.pdf");
        let mut dup = 2usize;
        while !used_names.insert(candidate.clone()) {
            candidate = format!("{i:0width$}_{stem}_{dup}.pdf");
            dup += 1;
        }

        let output_path = output_dir.join(&candidate);
        plans.push(SectionPlan {
            index: i,
            title: sec.title.clone(),
            start_page: sec.start_page,
            end_page,
            depth: sec.depth,
            output_filename: candidate,
            output_path,
            skip_reason,
        });
    }

    plans
}

const fn decimal_width(mut n: usize) -> usize {
    let mut digits = 1;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

/// High-level PDF splitter coordinating document reading, planning, dry-run display, and writing.
pub struct PdfSplitter {
    pdf_path: PathBuf,
    output_dir: PathBuf,
}

impl PdfSplitter {
    /// Creates a new [`PdfSplitter`] for `pdf_path` writing to `output_dir`.
    #[must_use]
    pub fn new(pdf_path: impl Into<PathBuf>, output_dir: impl Into<PathBuf>) -> Self {
        Self {
            pdf_path: pdf_path.into(),
            output_dir: output_dir.into(),
        }
    }

    /// Executes the split workflow, writing human-readable progress messages to `out`.
    pub fn split<W: Write>(
        &self,
        options: &SplitOptions,
        out: &mut W,
    ) -> Result<Vec<SectionPlan>, AppError> {
        let doc = PdfDocument::open(&self.pdf_path)?;
        let total_pages = doc.page_count();
        let raw_outline = doc.outlines()?;

        if raw_outline.is_empty() {
            let _ = writeln!(out, "No outline found. Cannot split by chapters.");
            return Ok(Vec::new());
        }

        let sections = process_outline_sections(&raw_outline, options.max_depth, total_pages);
        if sections.is_empty() {
            let _ = writeln!(out, "No sections found after filtering.");
            return Ok(Vec::new());
        }

        let plans = build_section_plans(&sections, total_pages, &self.output_dir);

        if options.dry_run {
            self.print_dry_run(&plans, out);
            return Ok(plans);
        }

        if !self.output_dir.exists() {
            fs::create_dir_all(&self.output_dir)
                .map_err(|e| AppError::output_io(&self.output_dir.display().to_string(), &e))?;
            let _ = writeln!(
                out,
                "Created output directory: {}",
                self.output_dir.display()
            );
        }

        let _ = writeln!(out, "Found {} sections. Starting split...", plans.len());
        for plan in &plans {
            if let Some(reason) = &plan.skip_reason {
                let _ = writeln!(
                    out,
                    "Skipping section: {} (Pages {}-{}) Reason: {}",
                    plan.title, plan.start_page, plan.end_page, reason
                );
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
            let _ = writeln!(
                out,
                "Saved: {} (Pages {}-{})",
                plan.output_filename,
                plan.start_page + 1,
                plan.end_page
            );
        }
        let _ = writeln!(out, "Split complete.");
        Ok(plans)
    }

    fn print_dry_run<W: Write>(&self, plans: &[SectionPlan], out: &mut W) {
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
