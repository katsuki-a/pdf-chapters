//! End-to-end integration tests for production CLI features, exit codes,
//! boundary-preserving filters, `inspect`, `--format json`, `--no-clobber`, and `--config`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pdf_chapters::cli::run_cli;
use pdf_chapters::error::ExitStatus;
use pdf_chapters::pdf::builder::{OutlineSpec, PdfBuilder};
use pdf_chapters::pdf::document::PdfDocument;

static FEAT_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = FEAT_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("pdf_chapters_feat_{prefix}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn build_oreilly_fixture() -> Vec<u8> {
    // 14-page O'Reilly-style book:
    // p.0 (1 page): Cover (unindexed!)
    // p.1..3 (2 pages): Preface (front matter)
    // p.3..6 (3 pages): Part I (p.3) -> Chapter 1: Fundamentals (p.3, SAME PAGE as Part I!)
    //                   -> 1.1 Modularity (p.4, depth 3)
    // p.6..10 (4 pages): Chapter 2: Architecture Styles (p.6, under Part I)
    // p.10..13 (3 pages): Index (p.10, back matter)
    // p.13..14 (1 page): Colophon (p.13, back matter)
    PdfBuilder::with_pages(14)
        .metadata("Software Architecture: The Hard Parts", "Neal Ford")
        .outline(OutlineSpec::new("Preface", 1))
        .outline(OutlineSpec::with_children(
            "Part I: Foundations",
            3,
            vec![
                OutlineSpec::with_children(
                    "Chapter 1: Fundamentals",
                    3,
                    vec![OutlineSpec::new("1.1 Modularity", 4)],
                ),
                OutlineSpec::new("Chapter 2: Architecture Styles", 6),
            ],
        ))
        .outline(OutlineSpec::new("Index", 10))
        .outline(OutlineSpec::new("Colophon", 13))
        .build()
}

#[test]
fn oreilly_config_deepest_and_boundary_preserving_matter_skip() {
    let tmp = TempDir::new("oreilly_cfg");
    let input = tmp.path().join("hard_parts.pdf");
    let out_dir = tmp.path().join("chapters");
    fs::write(&input, build_oreilly_fixture()).unwrap();

    let repo_cfg = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("configs")
        .join("oreilly.toml");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [
            "--config",
            repo_cfg.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            input.to_str().unwrap(),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(
        status,
        ExitStatus::Ok,
        "stderr: {}",
        String::from_utf8_lossy(&err)
    );

    // Preface, Index, and Colophon are skipped; Part I + Chapter 1 on p.3 resolves to Chapter 1!
    // And CRITICAL BOUNDARY PRESERVATION: Chapter 2 starts on p.6 and MUST end at p.10 (4 pages),
    // NOT swallow Index (p.10..13) + Colophon (p.13..14)!
    let mut files: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();

    // `start_index = 1` in `oreilly.toml`:
    // Structural sections were: [1: Preface (skipped), 2: Chapter 1, 3: Chapter 2, 4: Index (skipped), 5: Colophon (skipped)]
    assert_eq!(
        files,
        vec![
            "02_Chapter 1_ Fundamentals.pdf".to_string(),
            "03_Chapter 2_ Architecture Styles.pdf".to_string(),
        ]
    );

    let ch1 = PdfDocument::open(&out_dir.join("02_Chapter 1_ Fundamentals.pdf")).unwrap();
    let ch2 = PdfDocument::open(&out_dir.join("03_Chapter 2_ Architecture Styles.pdf")).unwrap();
    assert_eq!(ch1.page_count(), 3); // pages 3, 4, 5
    assert_eq!(ch2.page_count(), 4); // pages 6, 7, 8, 9 (Index on 10..14 NOT absorbed!)
    assert_eq!(ch1.metadata().author.as_deref(), Some("Neal Ford"));
    assert_eq!(
        ch1.metadata().title.as_deref(),
        Some("Chapter 1: Fundamentals")
    );
}

#[test]
fn include_unindexed_captures_leading_cover_pages() {
    let tmp = TempDir::new("unindexed");
    let input = tmp.path().join("book.pdf");
    let out_dir = tmp.path().join("out");
    fs::write(&input, build_oreilly_fixture()).unwrap();

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [
            input.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--include-unindexed",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(status, ExitStatus::Ok);

    let cover = PdfDocument::open(&out_dir.join("00_Front Matter.pdf")).unwrap();
    assert_eq!(cover.page_count(), 1); // page 0 before Preface at page 1!
}

#[test]
fn regex_include_exclude_priority_and_ignore_case() {
    let tmp = TempDir::new("regex");
    let input = tmp.path().join("book.pdf");
    let out_dir = tmp.path().join("out");
    fs::write(&input, build_oreilly_fixture()).unwrap();

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [
            "split",
            input.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "-d",
            "2",
            "--same-page=deepest",
            "--include",
            r"^chapter\s+\d+",
            "--exclude",
            "styles",
            "-i",
            "--format",
            "json",
            "--dry-run",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(status, ExitStatus::Ok);
    let json = String::from_utf8(out).unwrap();
    assert!(json.contains("\"written_count\": 1"));
    assert!(json.contains("\"skipped_count\": 4"));
    assert!(json.contains("Chapter 1: Fundamentals"));
    assert!(json.contains("matched exclude regex 'styles'"));
}

#[test]
fn inspect_subcommand_supports_text_and_json() {
    let tmp = TempDir::new("inspect");
    let input = tmp.path().join("book.pdf");
    fs::write(&input, build_oreilly_fixture()).unwrap();

    let mut out_txt = Vec::new();
    let mut err_txt = Vec::new();
    let st_txt = run_cli(
        ["inspect", input.to_str().unwrap()],
        &mut out_txt,
        &mut err_txt,
    );
    assert_eq!(st_txt, ExitStatus::Ok);
    let txt = String::from_utf8(out_txt).unwrap();
    assert!(txt.contains("Pages: 14"));
    assert!(txt.contains("Preface (p.2) [front-matter]"));
    assert!(txt.contains("1.1 Modularity (p.5)"));
    assert!(txt.contains("Index (p.11) [back-matter]"));

    let mut out_json = Vec::new();
    let mut err_json = Vec::new();
    let st_json = run_cli(
        [
            "inspect",
            "--format=json",
            "-d",
            "2",
            input.to_str().unwrap(),
        ],
        &mut out_json,
        &mut err_json,
    );
    assert_eq!(st_json, ExitStatus::Ok);
    let js = String::from_utf8(out_json).unwrap();
    assert!(js.contains("\"total_pages\": 14"));
    assert!(!js.contains("1.1 Modularity")); // depth 3 filtered out by `-d 2`
}

#[test]
fn exit_codes_follow_documented_contract() {
    let tmp = TempDir::new("exit_codes");

    // Exit 2: Invalid usage / bad regex / bad max-depth
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_cli(["--max-depth", "0", "a.pdf"], &mut out, &mut err),
        ExitStatus::Usage
    );
    assert_eq!(
        run_cli(["--include", "[unclosed", "a.pdf"], &mut out, &mut err),
        ExitStatus::Usage
    );

    // Exit 3: Missing or corrupt input PDF
    let missing = tmp.path().join("missing.pdf");
    assert_eq!(
        run_cli([missing.to_str().unwrap()], &mut out, &mut err),
        ExitStatus::InputPdf
    );

    let corrupt = tmp.path().join("corrupt.pdf");
    fs::write(&corrupt, b"not a pdf file").unwrap();
    assert_eq!(
        run_cli([corrupt.to_str().unwrap()], &mut out, &mut err),
        ExitStatus::InputPdf
    );

    // Exit 5: PDF without outline or zero sections after filter
    let no_outline = tmp.path().join("empty_outline.pdf");
    fs::write(&no_outline, PdfBuilder::with_pages(2).build()).unwrap();
    assert_eq!(
        run_cli([no_outline.to_str().unwrap()], &mut out, &mut err),
        ExitStatus::NoSections
    );

    // Exit 4: `--no-clobber` refuses to overwrite existing output PDF
    let book = tmp.path().join("book.pdf");
    let out_dir = tmp.path().join("out_clobber");
    fs::write(&book, build_oreilly_fixture()).unwrap();
    assert_eq!(
        run_cli(
            [book.to_str().unwrap(), "-o", out_dir.to_str().unwrap()],
            &mut out,
            &mut err
        ),
        ExitStatus::Ok
    );
    assert_eq!(
        run_cli(
            [
                book.to_str().unwrap(),
                "-o",
                out_dir.to_str().unwrap(),
                "--no-clobber",
            ],
            &mut out,
            &mut err
        ),
        ExitStatus::OutputIo
    );
}

#[test]
fn shell_completions_emit_non_empty_scripts() {
    for sh in ["bash", "zsh", "fish", "powershell"] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let st = run_cli(["completions", sh], &mut out, &mut err);
        assert_eq!(st, ExitStatus::Ok);
        assert!(String::from_utf8(out).unwrap().contains("pdf-chapters"));
    }
}
