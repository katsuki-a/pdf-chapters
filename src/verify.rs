//! Formal specification contracts, runtime postcondition verifiers, and Kani proof harnesses.
//!
//! Enforces Invariants I1–I7 defined in `docs/cli-requirements.md` §5:
//! - **I1 (Page Range Soundness)**: `0 <= start_page < end_page <= total_pages` for every writable plan.
//! - **I2 (Strict Monotonicity & Disjointness)**: `p[i].end_page <= p[j].start_page` for all writable `i < j`.
//! - **I3 (Complete Partition Conservation)**: when `include_unindexed` is active, `min_pages == 1`,
//!   and no content filters skip sections (with `total_pages > 0`), writable intervals partition `[0, total_pages)`
//!   with zero gaps and zero overlaps.
//! - **I4 (Min-Pages Contract)**: `end_page - start_page >= min_pages` for every writable plan.
//! - **I5 (Depth Bound)**: every non-synthetic bookmark section satisfies `depth < max_depth`.
//! - **I6 (Filename Safety & Idempotence)**: every sanitized stem and output filename is free of
//!   path traversal, illegal/control characters, trailing spaces/dots, Windows device names,
//!   exceeds 0 bytes, fits within `<= 255` UTF-8 bytes, and satisfies `sanitize(sanitize(s)) == sanitize(s)`.
//! - **I7 (Filename Uniqueness)**: all planned `output_filename`s in a split run are pairwise distinct.

use std::collections::HashSet;

use crate::sanitize::{
    is_illegal_filename_char, is_windows_reserved_name, sanitize_filename, MAX_SANITIZED_BYTES,
};
use crate::splitter::{SectionPlan, SplitOptions};

/// Violation returned if any formal invariant fails to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantViolation {
    pub code: &'static str,
    pub detail: String,
}

impl std::fmt::Display for InvariantViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.detail)
    }
}

/// Verifies all formal safety and idempotence properties (`I6`) on a sanitized filename stem
/// produced from `raw_input`.
pub fn verify_sanitized_stem(raw_input: &str, sanitized: &str) -> Result<(), InvariantViolation> {
    if sanitized.is_empty() {
        return Err(InvariantViolation {
            code: "I6_NON_EMPTY",
            detail: format!("sanitized stem for '{raw_input:?}' is empty"),
        });
    }
    if sanitized.len() > MAX_SANITIZED_BYTES {
        return Err(InvariantViolation {
            code: "I6_MAX_BYTES",
            detail: format!(
                "sanitized stem byte length {} exceeds {MAX_SANITIZED_BYTES}",
                sanitized.len()
            ),
        });
    }
    if sanitized == "." || sanitized == ".." {
        return Err(InvariantViolation {
            code: "I6_DOT_TRAVERSAL",
            detail: format!("sanitized stem '{sanitized}' is a dot traversal component"),
        });
    }
    if sanitized.ends_with(' ') || sanitized.ends_with('.') {
        return Err(InvariantViolation {
            code: "I6_TRAILING_DOT_OR_SPACE",
            detail: format!("sanitized stem '{sanitized}' ends with dot or space"),
        });
    }
    if let Some(bad) = sanitized.chars().find(|&c| is_illegal_filename_char(c)) {
        return Err(InvariantViolation {
            code: "I6_ILLEGAL_CHAR",
            detail: format!("sanitized stem contains illegal character {bad:?}"),
        });
    }
    if is_windows_reserved_name(sanitized) {
        return Err(InvariantViolation {
            code: "I6_WINDOWS_RESERVED",
            detail: format!("sanitized stem '{sanitized}' is a Windows reserved device name"),
        });
    }
    let twice = sanitize_filename(sanitized);
    if twice != sanitized {
        return Err(InvariantViolation {
            code: "I6_IDEMPOTENCE",
            detail: format!("non-idempotent sanitization: '{sanitized}' -> '{twice}'"),
        });
    }
    Ok(())
}

/// Verifies postconditions `I1`–`I7` over a computed slice of [`SectionPlan`] items.
pub fn verify_plan_invariants(
    plans: &[SectionPlan],
    total_pages: usize,
    options: &SplitOptions,
) -> Result<(), InvariantViolation> {
    let effective_max_depth = if options.all_depths {
        usize::MAX
    } else {
        options.max_depth
    };

    let mut seen_filenames: HashSet<&str> = HashSet::with_capacity(plans.len());
    let mut prev_writable_end: Option<usize> = None;
    let mut writable_pages_sum: usize = 0;

    for plan in plans {
        // I7: Filename uniqueness across the entire plan set
        if !seen_filenames.insert(plan.output_filename.as_str()) {
            return Err(InvariantViolation {
                code: "I7_UNIQUE_FILENAMES",
                detail: format!("duplicate output filename '{}'", plan.output_filename),
            });
        }

        // I6: Output filename structural safety
        if plan.output_filename.len() > 255
            || plan.output_filename.contains('/')
            || plan.output_filename.contains('\\')
            || !plan.output_filename.ends_with(".pdf")
        {
            return Err(InvariantViolation {
                code: "I6_OUTPUT_FILENAME_SAFETY",
                detail: format!("unsafe output filename '{}'", plan.output_filename),
            });
        }

        // I5: Structural depth bound (non-synthetic bookmark sections have `depth < max_depth`)
        if !plan.is_unindexed_prefix && plan.depth >= effective_max_depth {
            return Err(InvariantViolation {
                code: "I5_DEPTH_BOUND",
                detail: format!(
                    "section '{}' has depth {} >= max_depth {}",
                    plan.title, plan.depth, effective_max_depth
                ),
            });
        }

        if plan.is_writable() {
            // I1: Sound page bounds
            if plan.start_page >= plan.end_page || plan.end_page > total_pages {
                return Err(InvariantViolation {
                    code: "I1_PAGE_BOUNDS",
                    detail: format!(
                        "writable section '{}' has invalid range [{}..{}) for total_pages={total_pages}",
                        plan.title, plan.start_page, plan.end_page
                    ),
                });
            }

            // I2: Strict monotonicity & disjointness
            if let Some(prev_end) = prev_writable_end {
                if prev_end > plan.start_page {
                    return Err(InvariantViolation {
                        code: "I2_DISJOINT_MONOTONIC",
                        detail: format!(
                            "overlapping writable sections: previous ended at {prev_end}, '{}' starts at {}",
                            plan.title, plan.start_page
                        ),
                    });
                }
            }
            prev_writable_end = Some(plan.end_page);

            // I4: Minimum page count contract
            let span = plan.end_page - plan.start_page;
            if span < options.min_pages {
                return Err(InvariantViolation {
                    code: "I4_MIN_PAGES",
                    detail: format!(
                        "writable section '{}' has {span} pages < min_pages {}",
                        plan.title, options.min_pages
                    ),
                });
            }

            writable_pages_sum += span;
        }
    }

    // I3: Complete partition conservation when unindexed pages are included and no sections skipped
    let any_skipped = plans.iter().any(|p| !p.is_writable());
    if !plans.is_empty()
        && options.include_unindexed
        && options.min_pages == 1
        && !any_skipped
        && total_pages > 0
        && writable_pages_sum != total_pages
    {
        return Err(InvariantViolation {
            code: "I3_COMPLETE_PARTITION",
            detail: format!(
                "partition conservation failed: sum of writable pages {writable_pages_sum} != total_pages {total_pages}"
            ),
        });
    }

    Ok(())
}

// ============================================================================
// Kani Rust Verifier Symbolic Model-Checking Proof Harnesses (`cargo kani`)
// ============================================================================
#[cfg(kani)]
mod kani_proofs {
    use super::*;
    use crate::matter::MatterPolicy;
    use crate::pdf::document::OutlineItem;
    use crate::splitter::{plan_document_sections, SamePagePolicy};
    use std::path::Path;

    #[kani::proof]
    #[kani::unwind(10)]
    fn kani_prove_sanitize_safety_and_idempotence() {
        let len: usize = kani::any();
        kani::assume(len <= 8);
        let mut bytes = [0u8; 8];
        for i in 0..8 {
            bytes[i] = kani::any();
        }
        if let Ok(input) = core::str::from_utf8(&bytes[..len]) {
            let out = sanitize_filename(input);
            assert!(verify_sanitized_stem(input, &out).is_ok());
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn kani_prove_plan_invariants_symbolic() {
        let total_pages: usize = kani::any();
        kani::assume(total_pages >= 1 && total_pages <= 5);

        let p0: usize = kani::any();
        let p1: usize = kani::any();
        let p2: usize = kani::any();
        kani::assume(p0 <= total_pages && p1 <= total_pages && p2 <= total_pages);

        let d0: usize = kani::any();
        let d1: usize = kani::any();
        let d2: usize = kani::any();
        kani::assume(d0 <= 3 && d1 <= 3 && d2 <= 3);

        let items = vec![
            OutlineItem {
                title: String::from("A"),
                page: Some(p0),
                depth: d0,
            },
            OutlineItem {
                title: String::from("B"),
                page: Some(p1),
                depth: d1,
            },
            OutlineItem {
                title: String::from("C"),
                page: Some(p2),
                depth: d2,
            },
        ];

        let max_depth: usize = kani::any();
        kani::assume(max_depth >= 1 && max_depth <= 3);
        let deepest: bool = kani::any();
        let unindexed: bool = kani::any();
        let min_pages: usize = kani::any();
        kani::assume(min_pages >= 1 && min_pages <= 3);

        let opts = SplitOptions {
            max_depth,
            all_depths: false,
            same_page: if deepest {
                SamePagePolicy::Deepest
            } else {
                SamePagePolicy::Shallowest
            },
            include_unindexed: unindexed,
            front_matter: MatterPolicy::Keep,
            back_matter: MatterPolicy::Keep,
            include_regex: None,
            exclude_regex: None,
            min_pages,
            start_index: 0,
            prefix_width: None,
            no_clobber: false,
            preserve_metadata: true,
            dry_run: true,
            format: crate::splitter::OutputFormat::Text,
            quiet: false,
            verbose: false,
        };

        let plans = plan_document_sections(&items, total_pages, Path::new("out"), &opts);
        assert!(verify_plan_invariants(&plans, total_pages, &opts).is_ok());
    }
}
