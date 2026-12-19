---
name: pdf-splitting
description: >-
  Inspect, preview, and split PDF files by outline (bookmarks) using this
  repository's pure-Rust pdf-splitter CLI. Use when asked to split a PDF into
  chapters or sections, preview bookmark hierarchies, configure O'Reilly
  Part/Chapter or front/back-matter filtering, troubleshoot non-zero split exit
  codes, or validate changes to the pdf-splitter Rust crate.
license: MIT
compatibility: Requires Rust 1.82+ (cargo) or a prebuilt ./target/release/pdf-splitter binary.
metadata:
  author: katsuki-a
  version: "1.0.0"
---

# PDF Splitting (`pdf-splitter`)

Run commands from the repository root. Always follow the **Inspect → Preview → Execute** loop so outline depth and same-page conflicts are verified before writing files.

## Binary Resolution

Prefer the release binary when already built; otherwise build once with Cargo:

```bash
test -x ./target/release/pdf-splitter || cargo build --release --locked
```

## Workflow Checklist (Plan → Validate → Execute)

- [ ] **1. Inspect outline hierarchy** to determine nesting depth (`d=1`, `d=2`, ...) and whether `Part` and `Chapter` bookmarks share start pages:
  ```bash
  ./target/release/pdf-splitter inspect "<input.pdf>"
  ```
- [ ] **2. Preview & validate the split plan** (`--dry-run` creates no directories or files):
  - **Default (flat top-level chapters):**
    ```bash
    ./target/release/pdf-splitter --dry-run "<input.pdf>"
    ```
  - **O'Reilly / nested `Part -> Chapter` books (recommended preset):**
    ```bash
    ./target/release/pdf-splitter -c configs/oreilly.toml --dry-run "<input.pdf>"
    ```
- [ ] **3. Execute the split** once planned filenames and page ranges match user intent (add `--no-clobber` when targeting an existing shared directory):
  ```bash
  ./target/release/pdf-splitter -c configs/oreilly.toml -o "<output_dir>" "<input.pdf>"
  ```
- [ ] **4. Verify generated output**: confirm exit code `0` and check the reported `written_count` (or run [scripts/preview_and_split.sh](scripts/preview_and_split.sh) for an automated preview/execute wrapper).

## Gotchas

- **`Part I` and `Chapter 1` on the same page**: The default `--same-page shallowest` keeps `Part I` and drops `Chapter 1`'s title. Pass `-d 2 --same-page deepest` (or `-c configs/oreilly.toml`) to emit `Chapter 1` instead.
- **Unindexed cover/title pages before the first bookmark**: Pages `1..<first_bookmark>` are omitted by default. Pass `--include-unindexed` when the user wants full-book page conservation (`00_Front Matter.pdf`).
- **Excluding `Index` or `Preface` preserves chapter boundaries**: `--front-matter skip`, `--back-matter skip`, and `--exclude <REGEX>` skip emitting those files *after* computing structural boundaries, so trailing `Index` pages are never absorbed into the preceding chapter.
- **Exit code `5` (`NoSections`) is not a crash**: It means either the PDF has no outline (`inspect` shows `Outline Entries: 0`) or filters excluded every section. Adjust `-d`, `--include`, `--exclude`, or `--min-pages`.
- **Exit code `3` on encrypted PDFs**: `pdf-splitter` rejects password/DRM-encrypted PDFs cleanly. Decrypt first (e.g., `qpdf --decrypt input.pdf unlocked.pdf`).

## Progressive References & Helpers

- Read [references/cli-options-and-recipes.md](references/cli-options-and-recipes.md) when authoring custom `.toml`/`.yaml`/`.json` config files, parsing `--format json` output schemas, or recovering from exit codes `2`–`5`.
- Run [scripts/preview_and_split.sh](scripts/preview_and_split.sh) (`--preview` or `--apply`) to automate binary building, JSON dry-run validation, and post-split file verification.

## Validate Repository Changes

When modifying Rust source code in this repository, run the full verification gate before committing:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```
