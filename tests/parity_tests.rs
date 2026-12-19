//! Integration and parity tests verifying Phase 1 behavioral equivalence with the Python CLI,
//! plus PDF 1.5+ compressed `/ObjStm` & `/XRef` stream and named-destination support.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pdf_splitter::cli::run_cli;
use pdf_splitter::error::ExitStatus;
use pdf_splitter::pdf::builder::{OutlineSpec, PdfBuilder};
use pdf_splitter::pdf::document::PdfDocument;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("pdf_splitter_test_{prefix}_{pid}_{id}"));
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

fn build_simple_book() -> Vec<u8> {
    PdfBuilder::with_pages(5)
        .metadata("Test Book", "O'Reilly Author")
        .outline(OutlineSpec::new("Chapter 1", 1))
        .outline(OutlineSpec::new("Chapter 2", 3))
        .build()
}

#[test]
fn split_creates_expected_files_and_page_counts() {
    let tmp = TempDir::new("simple");
    let input = tmp.path().join("test_book.pdf");
    let output_dir = tmp.path().join("output");
    fs::write(&input, build_simple_book()).expect("write input pdf");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [input.to_str().unwrap(), "-o", output_dir.to_str().unwrap()],
        &mut out,
        &mut err,
    );

    assert_eq!(
        status,
        ExitStatus::Ok,
        "stderr: {}",
        String::from_utf8_lossy(&err)
    );
    assert!(output_dir.exists());

    let f0 = output_dir.join("00_Chapter 1.pdf");
    let f1 = output_dir.join("01_Chapter 2.pdf");
    assert!(f0.exists());
    assert!(f1.exists());

    let doc0 = PdfDocument::open(&f0).expect("open split 0");
    let doc1 = PdfDocument::open(&f1).expect("open split 1");
    assert_eq!(doc0.page_count(), 2);
    assert_eq!(doc1.page_count(), 2);
    assert_eq!(doc0.metadata().title.as_deref(), Some("Chapter 1"));
    assert_eq!(doc0.metadata().author.as_deref(), Some("O'Reilly Author"));
}

#[test]
fn dry_run_matches_python_output_and_creates_nothing() {
    let tmp = TempDir::new("dry_run");
    let input = tmp.path().join("test_book.pdf");
    let output_dir = tmp.path().join("output_dry_run");
    fs::write(&input, build_simple_book()).expect("write input pdf");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [
            input.to_str().unwrap(),
            "-o",
            output_dir.to_str().unwrap(),
            "--dry-run",
        ],
        &mut out,
        &mut err,
    );

    assert_eq!(status, ExitStatus::Ok);
    assert!(!output_dir.exists());
    let stdout = String::from_utf8(out).expect("utf8 stdout");
    assert!(stdout.contains("Dry Run: enabled"));
    assert!(stdout.contains("Dry run: 2 files would be written"));
    assert!(stdout.contains("Would save: 00_Chapter 1.pdf (Title: Chapter 1, Pages 2-3)"));
    assert!(stdout.contains("Would save: 01_Chapter 2.pdf (Title: Chapter 2, Pages 4-5)"));
}

#[test]
fn nested_outline_same_page_conflict_resolution_matches_python() {
    let tmp = TempDir::new("nested");
    let input = tmp.path().join("nested_test.pdf");
    let output_dir = tmp.path().join("output_nested");

    let pdf_bytes = PdfBuilder::with_pages(10)
        .outline(OutlineSpec::new("Root 1", 0))
        .outline(OutlineSpec::with_children(
            "Part 1",
            2,
            vec![OutlineSpec::new("Chapter 1", 2)],
        ))
        .outline(OutlineSpec::with_children(
            "Chapter 2",
            4,
            vec![OutlineSpec::new("Section 2.1", 4)],
        ))
        .build();
    fs::write(&input, pdf_bytes).expect("write nested pdf");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [
            input.to_str().unwrap(),
            "-o",
            output_dir.to_str().unwrap(),
            "-d",
            "2",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(status, ExitStatus::Ok);

    let mut files: Vec<String> = fs::read_dir(&output_dir)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();

    assert_eq!(
        files,
        vec![
            "00_Root 1.pdf".to_string(),
            "01_Part 1.pdf".to_string(),
            "02_Chapter 2.pdf".to_string(),
        ]
    );

    assert_eq!(
        PdfDocument::open(&output_dir.join("00_Root 1.pdf"))
            .unwrap()
            .page_count(),
        2
    );
    assert_eq!(
        PdfDocument::open(&output_dir.join("01_Part 1.pdf"))
            .unwrap()
            .page_count(),
        2
    );
    assert_eq!(
        PdfDocument::open(&output_dir.join("02_Chapter 2.pdf"))
            .unwrap()
            .page_count(),
        6
    );
}

#[test]
fn pdf15_compressed_objstm_xref_stream_and_named_destinations() {
    let tmp = TempDir::new("pdf15");
    let input = tmp.path().join("compressed_oreilly.pdf");
    let output_dir = tmp.path().join("split_out");

    let pdf_bytes = PdfBuilder::with_pages(8)
        .metadata("Fundamentals of Software Architecture", "Mark Richards")
        .outline(OutlineSpec::new("Preface", 0).named())
        .outline(OutlineSpec::with_children(
            "Part I: Foundations",
            2,
            vec![
                OutlineSpec::new("Chapter 1: Introduction", 3).named(),
                OutlineSpec::new("Chapter 2: Architectural Thinking", 6).named(),
            ],
        ))
        .build_pdf15_compressed();
    fs::write(&input, pdf_bytes).expect("write pdf15");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_cli(
        [
            input.to_str().unwrap(),
            "-o",
            output_dir.to_str().unwrap(),
            "-d",
            "2",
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

    let expected = [
        ("00_Preface.pdf", 2usize),
        ("01_Part I_ Foundations.pdf", 1usize),
        ("02_Chapter 1_ Introduction.pdf", 3usize),
        ("03_Chapter 2_ Architectural Thinking.pdf", 2usize),
    ];
    for (name, pages) in expected {
        let p = output_dir.join(name);
        assert!(p.exists(), "missing {name}");
        let d = PdfDocument::open(&p).expect("parse split output");
        assert_eq!(d.page_count(), pages, "wrong page count for {name}");
    }
}
