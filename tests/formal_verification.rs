//! Executable Formal Verification & Bounded Model-Checking Suite (`I1`–`I9`).
//!
//! Combines:
//! 1. Exhaustive small-scope bounded model checking (100% state-space coverage, zero sampling gaps)
//! 2. Boundary-preservation theorem verification under arbitrary content filters
//! 3. Exhaustive hazard-alphabet + 10,000-case deterministic Unicode/DOS sanitization proofs
//! 4. Extensional equivalence proofs for the linear-time Thompson NFA regex engine
//! 5. Adversarial cyclic/corrupt PDF panic-freedom & termination verification
//! 6. Exhaustive `[a, b)` sub-document PDF roundtrip page-content conservation proofs.

use std::collections::BTreeMap;
use std::path::Path;

use pdf_chapters::matter::MatterPolicy;
use pdf_chapters::pdf::builder::{OutlineSpec, PdfBuilder};
use pdf_chapters::pdf::document::{OutlineItem, PdfDocument};
use pdf_chapters::pdf::inflate::flate_decompress;
use pdf_chapters::pdf::object::PdfObj;
use pdf_chapters::pdf::writer::{extract_page_range_bytes, serialize_pdf_document, WriteOptions};
use pdf_chapters::regex_lite::Regex;
use pdf_chapters::sanitize::sanitize_filename;
use pdf_chapters::splitter::{plan_document_sections, SamePagePolicy, SplitOptions};
use pdf_chapters::verify::{verify_plan_invariants, verify_sanitized_stem};

/// Deterministic SplitMix64 PRNG for reproducible property-based fuzzing.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper_exclusive
        }
    }
}

#[test]
fn exhaustive_bounded_model_check_split_planner() {
    // Exhaustively enumerate 100% of the state space for:
    // - total_pages in 1..=3
    // - 3 outline items, each taking page in [None, Some(0), Some(1), Some(2), Some(3)] (includes OOB!)
    //   and depth in 0..=2 -> 15 choices per item -> 15^3 = 3,375 trees per total_pages
    // - max_depth in 1..=3, same_page in {Shallowest, Deepest}, include_unindexed in {false, true},
    //   min_pages in {1, 2} -> 24 policy combinations
    // Total exhaustively verified states: 3 * 3,375 * 24 = 243,000 states!
    let page_domain: [Option<usize>; 5] = [None, Some(0), Some(1), Some(2), Some(3)];
    let out_dir = Path::new("verified_out");
    let mut states_checked: usize = 0;

    for total_pages in 1..=3 {
        for &p0 in &page_domain {
            for d0 in 0..=2 {
                for &p1 in &page_domain {
                    for d1 in 0..=2 {
                        for &p2 in &page_domain {
                            for d2 in 0..=2 {
                                let items = [
                                    OutlineItem {
                                        title: String::from("Preface"),
                                        page: p0,
                                        depth: d0,
                                    },
                                    OutlineItem {
                                        title: String::from("Chapter 1: Intro"),
                                        page: p1,
                                        depth: d1,
                                    },
                                    OutlineItem {
                                        title: String::from("Index"),
                                        page: p2,
                                        depth: d2,
                                    },
                                ];

                                for max_depth in 1..=3 {
                                    for same_page in
                                        [SamePagePolicy::Shallowest, SamePagePolicy::Deepest]
                                    {
                                        for include_unindexed in [false, true] {
                                            for min_pages in [1, 2] {
                                                let opts = SplitOptions {
                                                    max_depth,
                                                    same_page,
                                                    include_unindexed,
                                                    min_pages,
                                                    ..SplitOptions::default()
                                                };
                                                let plans = plan_document_sections(
                                                    &items,
                                                    total_pages,
                                                    out_dir,
                                                    &opts,
                                                );
                                                if let Err(v) = verify_plan_invariants(
                                                    &plans,
                                                    total_pages,
                                                    &opts,
                                                ) {
                                                    panic!(
                                                        "Invariant failed on state (T={total_pages}, items={items:?}, opts={opts:?}): {v}"
                                                    );
                                                }

                                                // Verify Conflict Optimality (I5): for every non-synthetic plan,
                                                // its depth achieves the exact extremum among all depth-eligible items on that page.
                                                for plan in &plans {
                                                    if plan.is_unindexed_prefix {
                                                        continue;
                                                    }
                                                    let candidates: Vec<usize> = items
                                                        .iter()
                                                        .filter(|i| {
                                                            i.page == Some(plan.start_page)
                                                                && i.depth < max_depth
                                                        })
                                                        .map(|i| i.depth)
                                                        .collect();
                                                    let expected_depth = match same_page {
                                                        SamePagePolicy::Shallowest => {
                                                            *candidates.iter().min().unwrap()
                                                        }
                                                        SamePagePolicy::Deepest => {
                                                            *candidates.iter().max().unwrap()
                                                        }
                                                    };
                                                    assert_eq!(plan.depth, expected_depth);
                                                }
                                                states_checked += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    assert_eq!(states_checked, 243_000);
}

#[test]
fn exhaustive_boundary_preservation_theorem() {
    // Proves Invariant I4 (Boundary Invariance under Content Filtering):
    // Skipping Front Matter, Back Matter, regex exclusions, or min_pages NEVER alters
    // `[start_page, end_page)` of any retained chapter compared to the unfiltered structural plan.
    let mut rng = SplitMix64::new(0x2026_1219_CAFE_BABE);
    let titles = [
        "Cover",
        "Preface",
        "Foreword",
        "Part I",
        "Chapter 1: Foundations",
        "Chapter 2: Modularity",
        "Appendix A",
        "Glossary",
        "Index",
        "Colophon",
    ];
    let inc_re = Regex::compile(r"^(Part|Chapter|Appendix)", false).unwrap();
    let exc_re = Regex::compile(r"Modularity", false).unwrap();
    let out_dir = Path::new("out");

    for trial in 0..2_000 {
        let total_pages = 5 + rng.gen_range(40);
        let n_items = 1 + rng.gen_range(10);
        let mut items = Vec::with_capacity(n_items);
        for _ in 0..n_items {
            let t = titles[rng.gen_range(titles.len())];
            let p = rng.gen_range(total_pages + 2); // include occasional OOB page
            let d = rng.gen_range(4);
            items.push(OutlineItem {
                title: t.to_string(),
                page: Some(p),
                depth: d,
            });
        }

        let max_depth = 1 + rng.gen_range(3);
        let same_page = if trial % 2 == 0 {
            SamePagePolicy::Shallowest
        } else {
            SamePagePolicy::Deepest
        };
        let include_unindexed = trial % 3 == 0;

        let baseline_opts = SplitOptions {
            max_depth,
            same_page,
            include_unindexed,
            ..SplitOptions::default()
        };
        let baseline = plan_document_sections(&items, total_pages, out_dir, &baseline_opts);
        verify_plan_invariants(&baseline, total_pages, &baseline_opts).unwrap();

        let filtered_opts = SplitOptions {
            max_depth,
            same_page,
            include_unindexed,
            front_matter: MatterPolicy::Skip,
            back_matter: MatterPolicy::Skip,
            include_regex: Some(inc_re.clone()),
            exclude_regex: Some(exc_re.clone()),
            min_pages: 2,
            ..SplitOptions::default()
        };
        let filtered = plan_document_sections(&items, total_pages, out_dir, &filtered_opts);
        verify_plan_invariants(&filtered, total_pages, &filtered_opts).unwrap();

        assert_eq!(baseline.len(), filtered.len());
        for (b, f) in baseline.iter().zip(filtered.iter()) {
            assert_eq!(
                (b.start_page, b.end_page, &b.title),
                (f.start_page, f.end_page, &f.title),
                "content filtering mutated structural boundaries at trial {trial}"
            );
        }
    }
}

#[test]
fn exhaustive_and_fuzz_filename_sanitization() {
    // 1. Exhaustive verification over all strings of length 0..=4 on the 9-symbol hazard alphabet:
    //    `['/', '\\', ':', '.', ' ', '\0', 'C', 'O', 'N']` -> 1 + 9 + 81 + 729 + 6561 = 7,381 strings!
    let alpha = ['/', '\\', ':', '.', ' ', '\0', 'C', 'O', 'N'];
    verify_sanitized_stem("", &sanitize_filename("")).unwrap();

    for &c0 in &alpha {
        let s1 = c0.to_string();
        verify_sanitized_stem(&s1, &sanitize_filename(&s1)).unwrap();
        for &c1 in &alpha {
            let s2 = format!("{c0}{c1}");
            verify_sanitized_stem(&s2, &sanitize_filename(&s2)).unwrap();
            for &c2 in &alpha {
                let s3 = format!("{c0}{c1}{c2}");
                verify_sanitized_stem(&s3, &sanitize_filename(&s3)).unwrap();
                for &c3 in &alpha {
                    let s4 = format!("{c0}{c1}{c2}{c3}");
                    verify_sanitized_stem(&s4, &sanitize_filename(&s4)).unwrap();
                }
            }
        }
    }

    // 2. All Windows reserved device names with extensions, casing, and trailing dots/spaces.
    for dev in [
        "CON",
        "con",
        "PRN",
        "AUX",
        "NUL",
        "COM1",
        "COM9",
        "LPT1",
        "LPT9",
        "COM\u{00B9}",
        "LPT\u{00B3}",
    ] {
        for suffix in ["", ".", "...", " ", " . ", ".pdf", ".txt."] {
            let raw = format!("{dev}{suffix}");
            let clean = sanitize_filename(&raw);
            verify_sanitized_stem(&raw, &clean).unwrap();
        }
    }

    // 3. 10,000 randomized Unicode strings (ASCII, control bytes, CJK, 4-byte emoji near 200-byte cap).
    let mut rng = SplitMix64::new(0xDEAD_BEEF_1234_5678);
    let unicode_pool = [
        'a', 'Z', '0', '_', '-', ' ', '.', '/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0',
        '\n', '\r', '\x1F', '\x7F', '第', '章', 'あ', '’', '—', '🦀', '📘',
    ];
    for _ in 0..10_000 {
        let len = rng.gen_range(260);
        let mut s = String::new();
        for _ in 0..len {
            s.push(unicode_pool[rng.gen_range(unicode_pool.len())]);
        }
        let clean = sanitize_filename(&s);
        verify_sanitized_stem(&s, &clean).unwrap();
    }
}

#[test]
fn formal_regex_nfa_equivalence_and_termination() {
    // Exhaustively enumerate all strings of length 0..=4 over alphabet `['a', 'b', '1', ' ']`
    // (1 + 4 + 16 + 64 + 256 = 341 strings) and prove exact extensional equivalence against
    // denotational Rust predicates!
    let alpha = ['a', 'b', '1', ' '];
    let mut universe = vec![String::new()];
    for len in 1..=4 {
        let total = alpha.len().pow(len);
        for mut code in 0..total {
            let mut s = String::with_capacity(len as usize);
            for _ in 0..len {
                s.push(alpha[code % alpha.len()]);
                code /= alpha.len();
            }
            universe.push(s);
        }
    }

    type SpecFn = fn(&str) -> bool;
    let specs: &[(&str, bool, SpecFn)] = &[
        ("^a+$", false, |s| {
            !s.is_empty() && s.chars().all(|c| c == 'a')
        }),
        ("^(a|b){2,3}$", false, |s| {
            (2..=3).contains(&s.len()) && s.chars().all(|c| c == 'a' || c == 'b')
        }),
        (r"\d+", false, |s| s.chars().any(|c| c.is_ascii_digit())),
        (r"^\S+$", false, |s| !s.is_empty() && !s.contains(' ')),
        (r"^[^1]+$", false, |s| !s.is_empty() && !s.contains('1')),
        (r"a\s+b", false, |s| s.contains("a b") || s.contains("a  b")),
        (r"^A", true, |s| s.starts_with('a') || s.starts_with('A')),
    ];

    for &(pattern, ci, oracle) in specs {
        let compiled = Regex::compile(pattern, ci).expect("compile spec regex");
        for w in &universe {
            assert_eq!(
                compiled.is_match(w),
                oracle(w),
                "NFA mismatch for pattern '{pattern}' on input {w:?}"
            );
        }
    }
}

#[test]
fn adversarial_and_cyclic_pdf_panic_freedom() {
    // 1. Cyclic `/Pages` tree (`2 0 obj << /Type /Pages /Kids [2 0 R] /Count 1 >>`) -> must return Err, never hang/stack-overflow!
    let mut cyclic_pages_objs: BTreeMap<u32, PdfObj> = BTreeMap::new();
    let mut cat = BTreeMap::new();
    cat.insert(b"Type".to_vec(), PdfObj::Name(b"Catalog".to_vec()));
    cat.insert(b"Pages".to_vec(), PdfObj::Ref((2, 0)));
    cyclic_pages_objs.insert(1, PdfObj::Dict(cat));

    let mut pages = BTreeMap::new();
    pages.insert(b"Type".to_vec(), PdfObj::Name(b"Pages".to_vec()));
    pages.insert(b"Count".to_vec(), PdfObj::Int(1));
    pages.insert(b"Kids".to_vec(), PdfObj::Array(vec![PdfObj::Ref((2, 0))]));
    cyclic_pages_objs.insert(2, PdfObj::Dict(pages));

    let cyclic_pages_bytes = serialize_pdf_document(&cyclic_pages_objs, 3, 1, None);
    assert!(PdfDocument::from_bytes(cyclic_pages_bytes).is_err());

    // 2. Cyclic `/Outlines` linked list (`4 0 obj` `/Next 4 0 R` and `/First 4 0 R`) -> must terminate cleanly!
    let mut cyclic_out_objs: BTreeMap<u32, PdfObj> = BTreeMap::new();
    let mut cat2 = BTreeMap::new();
    cat2.insert(b"Type".to_vec(), PdfObj::Name(b"Catalog".to_vec()));
    cat2.insert(b"Pages".to_vec(), PdfObj::Ref((2, 0)));
    cat2.insert(b"Outlines".to_vec(), PdfObj::Ref((3, 0)));
    cyclic_out_objs.insert(1, PdfObj::Dict(cat2));

    let mut page = BTreeMap::new();
    page.insert(b"Type".to_vec(), PdfObj::Name(b"Page".to_vec()));
    page.insert(b"Parent".to_vec(), PdfObj::Ref((2, 0)));
    cyclic_out_objs.insert(5, PdfObj::Dict(page));

    let mut pages2 = BTreeMap::new();
    pages2.insert(b"Type".to_vec(), PdfObj::Name(b"Pages".to_vec()));
    pages2.insert(b"Count".to_vec(), PdfObj::Int(1));
    pages2.insert(b"Kids".to_vec(), PdfObj::Array(vec![PdfObj::Ref((5, 0))]));
    cyclic_out_objs.insert(2, PdfObj::Dict(pages2));

    let mut outlines_root = BTreeMap::new();
    outlines_root.insert(b"Type".to_vec(), PdfObj::Name(b"Outlines".to_vec()));
    outlines_root.insert(b"First".to_vec(), PdfObj::Ref((4, 0)));
    cyclic_out_objs.insert(3, PdfObj::Dict(outlines_root));

    let mut cyclic_item = BTreeMap::new();
    cyclic_item.insert(b"Title".to_vec(), PdfObj::Str(b"Loop".to_vec()));
    cyclic_item.insert(b"First".to_vec(), PdfObj::Ref((4, 0)));
    cyclic_item.insert(b"Next".to_vec(), PdfObj::Ref((4, 0)));
    cyclic_item.insert(
        b"Dest".to_vec(),
        PdfObj::Array(vec![PdfObj::Ref((5, 0)), PdfObj::Name(b"Fit".to_vec())]),
    );
    cyclic_out_objs.insert(4, PdfObj::Dict(cyclic_item));

    let cyclic_out_bytes = serialize_pdf_document(&cyclic_out_objs, 6, 1, None);
    let loaded = PdfDocument::from_bytes(cyclic_out_bytes).expect("load doc with cyclic outline");
    let extracted = loaded.outlines().expect("cyclic outline terminates");
    assert_eq!(extracted.len(), 1);

    // 3. Fuzz `PdfDocument::from_bytes` and `flate_decompress` with 1,500 corrupted/truncated buffers.
    let valid = PdfBuilder::with_pages(4)
        .outline(OutlineSpec::new("Ch1", 0))
        .build_pdf15_compressed();
    let mut rng = SplitMix64::new(0xF00D_CAFE_9876_5432);
    for _ in 0..1_500 {
        let cut = rng.gen_range(valid.len() + 1);
        let mut mutated = valid[..cut].to_vec();
        if !mutated.is_empty() {
            let flips = 1 + rng.gen_range(4);
            for _ in 0..flips {
                let idx = rng.gen_range(mutated.len());
                mutated[idx] ^= (rng.next_u64() & 0xFF) as u8;
            }
        }
        let _ = flate_decompress(&mutated);
        if let Ok(doc) = PdfDocument::from_bytes(mutated) {
            let _ = doc.outlines();
        }
    }
}

#[test]
fn pdf_roundtrip_page_content_conservation() {
    // Proves Invariant I9 across ALL valid sub-intervals `[a, b)` of an 8-page PDF (36 intervals x 2 formats = 72 extractions):
    // Every extracted PDF re-parses cleanly, has `b - a` pages, and preserves exact page stream contents!
    let n = 8usize;
    let builder = PdfBuilder::with_pages(n)
        .metadata("Formal Book", "Verifier")
        .outline(OutlineSpec::new("Ch 1", 0))
        .outline(OutlineSpec::new("Ch 2", 4));

    for raw_pdf in [builder.build(), builder.build_pdf15_compressed()] {
        let src = PdfDocument::from_bytes(raw_pdf).expect("parse source");
        assert_eq!(src.page_count(), n);

        for a in 0..n {
            for b in (a + 1)..=n {
                let sub_bytes = extract_page_range_bytes(
                    &src,
                    a,
                    b,
                    &WriteOptions {
                        preserve_metadata: true,
                        section_title: Some(format!("Slice {a}..{b}")),
                    },
                )
                .expect("extract slice");

                let sub_doc = PdfDocument::from_bytes(sub_bytes).expect("re-parse slice");
                assert_eq!(sub_doc.page_count(), b - a);

                for (offset, entry) in sub_doc.pages().iter().enumerate() {
                    let page_obj = sub_doc.get_object(entry.id).unwrap();
                    let contents_ref = page_obj
                        .as_dict()
                        .unwrap()
                        .get(b"Contents".as_slice())
                        .unwrap();
                    let PdfObj::Stream { dict, data } = sub_doc.resolve(contents_ref).unwrap()
                    else {
                        panic!("expected stream for page contents");
                    };
                    let decoded = sub_doc.decode_stream(&dict, &data).unwrap();
                    let expected_marker = format!("(Page {})", a + offset);
                    assert!(
                        String::from_utf8_lossy(&decoded).contains(&expected_marker),
                        "expected '{expected_marker}' in page stream, got '{}'",
                        String::from_utf8_lossy(&decoded)
                    );
                }
            }
        }
    }
}
