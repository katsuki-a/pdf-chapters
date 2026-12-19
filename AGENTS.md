# AGENTS.md - Project Directive

## 1. Project Mission
**Goal:** Provide a fast, formally verified, standalone **Rust CLI Tool (`pdf-chapters`)** for splitting PDF files along their outline (bookmarks).
**Target:** Optimized for **O'Reilly-style technical books** (`Front Matter -> Part -> Chapter -> Section -> Back Matter`), while working reliably on any standards-compliant unencrypted PDF with bookmarks.

## 2. Core Functionality
*   **Commands:** `split` (default when omitted), `inspect` (outline tree & metadata diagnostics), and `completions` (`bash`, `zsh`, `fish`, `powershell`).
*   **Smart Hierarchical Splitting:**
    *   Configurable depth (`-d, --max-depth <N>`, `--all-depths`).
    *   Configurable same-page conflict resolution (`--same-page shallowest|deepest`).
    *   Optional unindexed front-page extraction (`--include-unindexed`).
    *   Boundary-preserving Front Matter (`--front-matter keep|skip`), Back Matter (`--back-matter keep|skip`), Regex filters (`--include`, `--exclude`, `-i`), and `--min-pages`.
*   **Safety & Automation:**
    *   Idempotent cross-platform filename sanitization (eliminating illegal/control chars, traversal, Windows device names, and >255-byte overflows).
    *   Atomic file writes + `--no-clobber` overwrite protection.
    *   Structured `--format json` output, `.toml`/`.yaml`/`.json` `--config` presets (`configs/oreilly.toml`), and documented exit codes (`0`, `2`, `3`, `4`, `5`).

## 3. Architecture
Pure safe Rust (`#![forbid(unsafe_code)]`, zero external runtime dependencies):
*   `src/main.rs` & `src/lib.rs`: Crate entry points.
*   `src/cli.rs`: Argument parsing, config merging (`CLI > Config > Default`), completions, and exit-code dispatch.
*   `src/splitter.rs`: Two-phase boundary-preserving section planner, `inspect`, JSON/text formatters, and splitter orchestration.
*   `src/pdf/`: PDF 1.0–1.7+ engine (`lexer.rs`, `object.rs`, `inflate.rs`, `document.rs`, `writer.rs`, `builder.rs`) supporting traditional `xref`, `/XRef` streams with PNG/TIFF predictors, `/ObjStm`, named destinations, attribute inheritance, and reachability GC.
*   `src/regex_lite.rs`: Linear-time $O(|w|\cdot|Q|)$ Thompson NFA regex engine.
*   `src/matter.rs`: Phase-monotonic O'Reilly front/back-matter classifier.
*   `src/config.rs`: TOML, YAML, and JSON configuration loader.
*   `src/sanitize.rs`: Cross-platform idempotent filename sanitizer.
*   `src/verify.rs`: Runtime postcondition contract checks (`I1`–`I7`) and Kani (`#[cfg(kani)]`) proof harnesses.

## 4. Development & Verification Standards
*   **Toolchain:** Rust 1.82+ (`edition = "2021"`, `#![forbid(unsafe_code)]`).
*   **Formatting & Linting:** `cargo fmt --all -- --check` and `cargo clippy --all-targets -- -D warnings`.
*   **Testing & Formal Verification:** `cargo test --all-targets` runs unit tests, CLI feature tests, PDF 1.5 parity tests, and the 243,000-state bounded model-checking & fuzzing suite (`tests/formal_verification.rs`).
*   **Commits:** Follow Conventional Commits in English per `.github/git-commit-instructions.md`.
