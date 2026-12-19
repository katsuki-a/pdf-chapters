# PDF Splitter CLI — Requirements & Formal Specification (Rust Rewrite)

## 1. Purpose & Scope

`pdf-splitter` is a standalone, cross-platform Rust command-line tool for splitting PDF documents along their outline (bookmark) hierarchy. While optimized for technical books (such as O'Reilly publications organized as `Front Matter -> Part -> Chapter -> Section -> Back Matter`), it works reliably on any standards-compliant PDF containing bookmarks.

This document defines:
1. Functional and UX requirements for a production-grade CLI.
2. Behavioral parity requirements for Phase 1 migration from the Python prototype.
3. Defects identified in the legacy Python prototype and how the Rust design eliminates them.
4. Formal mathematical invariants verified via exhaustive bounded model checking, property-based testing, runtime contracts, and Kani proof harnesses.

---

## 2. CLI Design Principles

Following modern CLI guidelines ([clig.dev](https://clig.dev)) and `docs/plan.md`:

1. **Predictable I/O Contract**:
   - Human-readable summaries go to `stdout` (or machine-readable JSON when `--format json` is passed).
   - Errors, warnings, and `--verbose` diagnostics go to `stderr`.
   - Every failure class maps to a distinct, documented non-zero exit code.
2. **Safe Defaults & Previewability**:
   - `--dry-run` computes the exact split plan and verifies all formal invariants without creating directories or writing files.
   - Existing output files are protected when `--no-clobber` is enabled, and file writes use atomic temporary-file placement in the destination directory so interrupted runs never leave half-written PDFs.
   - Filename sanitization eliminates path traversal, control characters, OS-reserved names, and filesystem byte-length overflows.
3. **Progressive Disclosure of Complexity**:
   - Zero-config default works out of the box: `pdf-splitter book.pdf`.
   - Power users and CI pipelines can compose `inspect`, `--max-depth`, `--same-page`, `--include`, `--exclude`, `--front-matter`, `--back-matter`, `--include-unindexed`, `--min-pages`, `--config`, and `--format json`.
4. **Zero-Unsafe, Zero-External-Runtime-Dependency Portability**:
   - `#![forbid(unsafe_code)]` throughout the entire crate.
   - Pure safe Rust implementation of PDF 1.0–1.7+ parsing (traditional `xref` tables, incremental updates, PDF 1.5+ compressed `/XRef` streams with PNG/TIFF predictors, `/ObjStm` object streams, RFC 1950/1951 DEFLATE decompression, PDFDocEncoding & UTF-16BE/LE strings, indirect/named destinations, page-tree attribute inheritance, reachability-based object garbage collection, metadata & sub-outline preservation).

---

## 3. Functional Requirements

### 3.1. Commands & Backward-Compatible Invocation

The binary (`pdf-splitter`) supports both direct invocation (100% compatible with the Python CLI) and explicit subcommands:

- `pdf-splitter [OPTIONS] <INPUT_FILE>` (alias for `pdf-splitter split [OPTIONS] <INPUT_FILE>`)
- `pdf-splitter split [OPTIONS] <INPUT_FILE>` — Split a PDF by outline bookmarks.
- `pdf-splitter inspect [OPTIONS] <INPUT_FILE>` — Display PDF metadata, page count, and the full hierarchical outline tree (depths, 1-based target pages, effective spans, and front/back-matter tags) in `text` or `json` format.
- `pdf-splitter completions <bash|zsh|fish|powershell>` — Emit shell completion scripts to `stdout`.

### 3.2. Splitting & Outline Processing Requirements

| Feature | Flag / Option | Default | Requirement |
| :--- | :--- | :--- | :--- |
| Input PDF | `<INPUT_FILE>` | Required | Path to an unencrypted PDF file with an outline. |
| Output directory | `-o, --output <DIR>` | `<stem>_split` beside input | Destination directory for generated PDF files. |
| Maximum depth | `-d, --max-depth <N>` | `1` | 1-indexed maximum outline depth (`depth < max_depth`). Must be `>= 1`. `--all-depths` removes the depth cap. |
| Same-page conflict policy | `--same-page <POLICY>` | `shallowest` | `shallowest`: keep top-most ancestor when parent & child share a start page (Python parity). `deepest`: keep most specific child within `max_depth` (solves `Part I` + `Chapter 1` sharing a start page). |
| Unindexed leading pages | `--include-unindexed` | `false` | Emit pages `[0, first_bookmark_page)` as a leading `Front Matter` section when `first_bookmark_page > 0`. |
| Front-matter policy | `--front-matter <keep\|skip>` | `keep` | Keep or skip recognized front-matter sections (Cover, Preface, Foreword, TOC, Copyright, etc.) before the first body chapter. |
| Back-matter policy | `--back-matter <keep\|skip>` | `keep` | Keep or skip recognized back-matter sections (Index, Colophon, Glossary, About the Author, Bibliography). |
| Regex inclusion | `--include <REGEX>` | None | Only emit sections whose title matches `<REGEX>` (linear-time Thompson NFA). |
| Regex exclusion | `--exclude <REGEX>` | None | Skip sections whose title matches `<REGEX>` (`--exclude` takes precedence over `--include`). |
| Case-insensitive regex | `-i, --ignore-case` | `false` | Case-insensitive matching for `--include` and `--exclude`. |
| Minimum page count | `--min-pages <N>` | `1` | Skip sections with fewer than `<N>` pages (`N >= 1`). |
| Start index | `--start-index <N>` | `0` | Starting numeric prefix for output filenames (`0` -> `00_...`, `1` -> `01_...`). |
| Prefix width | `--prefix-width <N>` | `auto` (`max(2, digits)`) | Zero-padded numeric width for filename prefixes. |
| Overwrite protection | `--no-clobber` / `--overwrite` | `--overwrite` | `--no-clobber` aborts before writing if any planned target file already exists. |
| Metadata preservation | `--preserve-metadata` / `--no-metadata` | `--preserve-metadata` | Preserve original `/Info` metadata and set section `/Title`. |
| Dry run | `--dry-run` | `false` | Preview planned writes and skipped sections without filesystem mutations. |
| Output format | `--format <text\|json>` | `text` | Human-readable text or structured JSON report. |
| Verbosity & logging | `-q, --quiet`, `-v, --verbose`, `--log-file <PATH>` | Normal | Control console verbosity and optional structured log output file. |
| Configuration file | `-c, --config <PATH>` | None | Load defaults from `.toml`, `.json`, or `.yaml`/`.yml` (`CLI > Config > Default`). |

### 3.3. Boundary Preservation Rule (Critical Filtering Semantics)

Splitting proceeds in **two distinct phases**:
1. **Structural Boundary Partitioning**:
   - Filter raw bookmarks by structural depth (`depth < max_depth`).
   - Resolve same-page conflicts (`--same-page shallowest|deepest`).
   - Compute half-open page intervals $[p_i, p_{i+1})$ (and $[p_{\text{last}}, N_{\text{pages}})$), plus optional $[0, p_0)$ when `--include-unindexed` is active.
2. **Content Selection Filtering**:
   - Apply `--front-matter`, `--back-matter`, `--include`, `--exclude`, and `--min-pages` as skip predicates on the already-bounded sections.

> **Why this matters**: If `Chapter 10` starts on page 400 and `Index` starts on page 450 of a 480-page book, passing `--exclude '^Index$'` or `--back-matter skip` **must keep `Chapter 10` bounded to pages 400–449**, never absorbing pages 450–480 into `Chapter 10`.

### 3.4. Exit Code Contract

| Exit Code | Constant | Meaning |
| :---: | :--- | :--- |
| `0` | `EXIT_OK` | Command succeeded (`--dry-run` previewed or PDF sections written). |
| `2` | `EXIT_USAGE` | Invalid CLI flag, invalid regex, or malformed configuration file. |
| `3` | `EXIT_INPUT_PDF` | Input file missing, unreadable, encrypted, or invalid/corrupt PDF structure. |
| `4` | `EXIT_OUTPUT_IO` | Output directory creation failed, `--no-clobber` collision, or file write failure. |
| `5` | `EXIT_NO_SECTIONS` | PDF has no outline, or zero writable sections remain after filtering. |

---

## 4. Defects Identified in the Python Prototype

A rigorous audit of `src/cli.py`, `src/splitter.py`, and `src/utils.py` uncovered eight concrete classes of defects to eliminate in Rust:

1. **D-01 — Incomplete Filename Sanitization (`src/utils.py`)**:
   - Only `[\\/*?:"<>|]` were replaced. Embedded `\r`/`\n`/NUL/ASCII control bytes (common in multi-line PDF bookmark titles), empty titles, `.` / `..`, trailing dots/spaces, Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`), and >255-byte filenames (`ENAMETOOLONG`) were unhandled.
2. **D-02 — Fixed 2-Digit Index Overflow & Intra-Run Collisions**:
   - `f"{i:02d}_..."` breaks lexicographic ordering when a book has `>= 100` split sections (`100_` sorts between `10_` and `11_`).
3. **D-03 — Unvalidated Destination Page Bounds**:
   - Out-of-range (`page >= total_pages` or `page < 0`) or unresolved destinations in malformed PDFs could trigger unhandled indexing errors.
4. **D-04 — Unrecoverable Unindexed Front Pages**:
   - Pages before the first bookmark (`0..first_page`) were silently dropped with no option to retain them.
5. **D-05 — Rigid Same-Page Parent/Child Priority**:
   - Always keeping the shallowest item prevented chapter-level splitting in books where `Part I` and `Chapter 1` start on the exact same page.
6. **D-06 — Silent Exit Code `0` on Missing Outline / Empty Split**:
   - Printing `"No outline found."` and exiting `0` caused automation scripts to treat failed splits as successful.
7. **D-07 — Non-Atomic Direct File Writes & Overwrite Hazards**:
   - Partial writes on disk-full or I/O errors left corrupt truncated `.pdf` files in the output directory, and existing files were overwritten without a `--no-clobber` safeguard.
8. **D-08 — Page-Object Reachability Bloat & Cyclic PDF Vulnerability**:
   - Cross-chapter `/Link` annotations or cyclic `/Next`/`/Kids` pointers in malformed PDFs were not bounded by explicit cycle detection and page-boundary pruning.

---

## 5. Formal Verification Specification

The Rust implementation proves the following invariants across **exhaustive bounded model checking**, **Kani symbolic proof harnesses (`#[cfg(kani)]`)**, **10,000+ property-based metamorphic tests**, and **runtime postcondition assertions**:

- **I1 (Page Range Soundness)**:
  $$\forall s \in \text{Writable}(P),\quad 0 \le s.\text{start\_page} < s.\text{end\_page} \le N_{\text{pages}}$$
- **I2 (Strict Monotonicity & Pairwise Disjointness)**:
  $$\forall i < j \in \text{Writable}(P),\quad s_i.\text{end\_page} \le s_j.\text{start\_page}$$
- **I3 (Complete Partition Conservation)**:
  When `include_unindexed = true`, `min_pages = 1`, no content filters are active, and $N_{\text{pages}} > 0$ with at least one valid bookmark:
  $$\bigsqcup_{s \in \text{Writable}(P)} [s.\text{start\_page}, s.\text{end\_page}) = [0, N_{\text{pages}})$$
- **I4 (Boundary Invariance under Content Filtering)**:
  For any section $s$ retained under content filters (`include`, `exclude`, `front_matter`, `back_matter`, `min_pages`), $[s.\text{start\_page}, s.\text{end\_page})$ is identical to its interval in the unfiltered structural plan.
- **I5 (Depth & Conflict Optimality)**:
  Every structural split point satisfies $\text{depth} < \text{max\_depth}$, has a unique `start_page`, and attains minimal depth (`Shallowest`) or maximal depth (`Deepest`) among all eligible bookmarks targeting that page.
- **I6 (Sanitization Safety & Idempotence)**:
  For every input string $x \in \Sigma^*$, $y = \text{sanitize}(x)$ is non-empty, $\le 200$ UTF-8 bytes, contains no path separators, control characters, Windows illegal characters, trailing dots/spaces, `.` / `..`, or bare Windows device names, and satisfies $\text{sanitize}(\text{sanitize}(x)) = \text{sanitize}(x)$.
- **I7 (Filename Uniqueness)**:
  All writable plans in a single execution have pairwise distinct `output_filename` values.
- **I8 (Linear-Time Regex Termination)**:
  Thompson NFA execution transitions over at most $|Q|$ states per character with epsilon-closure cycle prevention, guaranteeing termination in $O(|w| \cdot |Q|)$ steps for all patterns and inputs.
- **I9 (PDF Sub-Document Fidelity)**:
  Extracting $[a, b)$ from an $N$-page PDF yields a valid PDF document with exactly $b - a$ pages whose page streams match source pages $a \dots b-1$.
