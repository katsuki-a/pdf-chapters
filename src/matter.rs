//! O'Reilly-aware Front Matter and Back Matter section classification.

/// Semantic classification of an outline section in a technical book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    /// Leading matter prior to the first main body chapter (Cover, Preface, Foreword, TOC, etc.).
    FrontMatter,
    /// Core book content (Parts, Chapters, Appendices).
    Body,
    /// Trailing reference matter (Index, Colophon, About the Author(s), Glossary, Bibliography).
    BackMatter,
}

impl SectionKind {
    /// Stable lowercase identifier used in CLI `inspect` and `--format json` output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FrontMatter => "front_matter",
            Self::Body => "body",
            Self::BackMatter => "back_matter",
        }
    }
}

/// Policy applied to recognized front-matter or back-matter sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatterPolicy {
    /// Keep the section as an output PDF file (default).
    #[default]
    Keep,
    /// Skip writing this section while preserving neighboring chapter page boundaries.
    Skip,
}

impl MatterPolicy {
    /// Parses `"keep"` or `"skip"` (case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "keep" => Some(Self::Keep),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Skip => "skip",
        }
    }
}

/// Classifies an ordered sequence of section titles into [`SectionKind`].
///
/// Front-matter matching is phase-monotonic: once the first [`SectionKind::Body`] or
/// [`SectionKind::BackMatter`] section has been encountered, subsequent sections are never
/// classified as `FrontMatter` even if a chapter title happens to contain words like "Preface".
#[must_use]
pub fn classify_sections(titles: &[(&str, bool)]) -> Vec<SectionKind> {
    let mut seen_non_front = false;
    let mut kinds = Vec::with_capacity(titles.len());

    for &(title, is_synthetic_unindexed) in titles {
        if is_synthetic_unindexed {
            kinds.push(SectionKind::FrontMatter);
            continue;
        }
        if is_back_matter_title(title) {
            seen_non_front = true;
            kinds.push(SectionKind::BackMatter);
        } else if !seen_non_front && is_front_matter_title(title) {
            kinds.push(SectionKind::FrontMatter);
        } else {
            seen_non_front = true;
            kinds.push(SectionKind::Body);
        }
    }

    kinds
}

/// Returns `true` if `title` matches standard O'Reilly / technical book front-matter headings.
#[must_use]
pub fn is_front_matter_title(title: &str) -> bool {
    let norm = normalize_heading(title);
    matches!(
        norm.as_str(),
        "cover"
            | "front cover"
            | "title page"
            | "half title"
            | "copyright"
            | "copyright page"
            | "dedication"
            | "table of contents"
            | "contents"
            | "brief contents"
            | "foreword"
            | "preface"
            | "acknowledgments"
            | "acknowledgements"
            | "conventions used in this book"
            | "using code examples"
            | "o'reilly online learning"
            | "o\u{2019}reilly online learning"
            | "how to contact us"
            | "praise for"
            | "front matter"
    ) || norm.starts_with("praise for ")
}

/// Returns `true` if `title` matches standard O'Reilly / technical book back-matter headings.
#[must_use]
pub fn is_back_matter_title(title: &str) -> bool {
    let norm = normalize_heading(title);
    matches!(
        norm.as_str(),
        "index"
            | "colophon"
            | "about the author"
            | "about the authors"
            | "author bio"
            | "glossary"
            | "bibliography"
            | "back cover"
            | "back matter"
    )
}

fn normalize_heading(title: &str) -> String {
    title
        .trim()
        .trim_matches(|c: char| matches!(c, '.' | ':' | '-' | '_'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_oreilly_book_lifecycle() {
        let items = [
            ("Cover", false),
            ("Preface", false),
            ("Chapter 1. Introduction", false),
            ("Preface", false), // After body starts, even "Preface" is treated as Body
            ("Index", false),
            ("Colophon", false),
        ];
        let kinds = classify_sections(&items);
        assert_eq!(
            kinds,
            vec![
                SectionKind::FrontMatter,
                SectionKind::FrontMatter,
                SectionKind::Body,
                SectionKind::Body,
                SectionKind::BackMatter,
                SectionKind::BackMatter,
            ]
        );
    }
}
