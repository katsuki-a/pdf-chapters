# PDF Chapters CLI (`pdf-chapters`)

A fast, standalone, formally verified **Rust CLI** for splitting PDF files along their outline (bookmark) hierarchy.

Designed especially for **O'Reilly-style technical books** (`Front Matter -> Part -> Chapter -> Section -> Back Matter`) while working reliably on any unencrypted PDF with bookmarks — including PDF 1.5+ compressed `/ObjStm` object streams, `/XRef` streams with PNG/TIFF predictors, UTF-16BE/PDFDocEncoding titles, and named destinations.

---

## Highlights

- **Zero External Runtime Dependencies & `#![forbid(unsafe_code)]`**: Pure safe Rust PDF 1.0–1.7+ engine, RFC 1950/1951 DEFLATE decoder, and linear-time Thompson NFA regex engine compiled into a single native binary.
- **Smart Hierarchical Splitting**:
  - Control nesting depth (`-d, --max-depth <N>` or `--all-depths`).
  - Choose same-page parent/child conflict policy (`--same-page shallowest` or `--same-page deepest` when `Part I` and `Chapter 1` start on the same page).
  - Optionally capture unindexed cover pages before the first bookmark (`--include-unindexed`).
- **Boundary-Preserving Filters**:
  - Skip O'Reilly front matter (`--front-matter skip`) and back matter (`--back-matter skip`) or filter with `--include <REGEX>` / `--exclude <REGEX>` (`-i` for case-insensitive) **without** corrupting neighboring chapter end pages.
- **Automation-Ready UX**:
  - Inspect outline trees before splitting (`pdf-chapters inspect`), preview plans safely (`--dry-run`), emit machine-readable JSON (`--format json`), protect existing files (`--no-clobber`), load book presets (`-c configs/oreilly.toml`), and rely on documented exit codes (`0`, `2`, `3`, `4`, `5`).
- **Formally Verified Core**:
  - Backed by 243,000-state exhaustive bounded model checking, runtime postcondition contracts, property/fuzz tests, and Kani proof harnesses (see [`docs/verification.md`](docs/verification.md)).

---

## Installation

### Build from Source (Rust 1.82+)

```bash
git clone https://github.com/katsuki-a/pdf-chapters.git
cd pdf-chapters

# Build optimized release binary at ./target/release/pdf-chapters
cargo build --release --locked

# Or install into ~/.cargo/bin
cargo install --path . --locked
```

---

## Quick Start

### 1. Inspect the PDF's outline hierarchy

```bash
pdf-chapters inspect my_book.pdf
```

### 2. Preview the planned split (`--dry-run`)

```bash
# Top-level bookmarks (default: -d 1)
pdf-chapters --dry-run my_book.pdf

# O'Reilly preset: split by Chapter (-d 2), prefer Chapter over Part on shared pages,
# and skip Front Matter (Preface/TOC) & Back Matter (Index/Colophon)
pdf-chapters --config configs/oreilly.toml --dry-run my_book.pdf
```

### 3. Execute the split

```bash
# Writes to ./my_book_split/ by default
pdf-chapters my_book.pdf

# Or write to a custom directory using the O'Reilly preset
pdf-chapters --config configs/oreilly.toml -o ./chapters my_book.pdf
```

For detailed recipes and troubleshooting, see **[`docs/how-to-use.md`](docs/how-to-use.md)**.

---

## CLI Reference

```text
USAGE:
    pdf-chapters [OPTIONS] <INPUT_FILE>
    pdf-chapters split [OPTIONS] <INPUT_FILE>
    pdf-chapters inspect [OPTIONS] <INPUT_FILE>
    pdf-chapters completions <bash|zsh|fish|powershell>
```

### Options (`split` / default)

| Option | Default | Description |
| :--- | :---: | :--- |
| `-o, --output <DIR>` | `<stem>_split` | Destination directory for split PDF files |
| `-d, --max-depth <N>` | `1` | Maximum 1-based outline depth to split (`>= 1`) |
| `--all-depths` | `false` | Split across all outline nesting levels |
| `--same-page <POLICY>` | `shallowest` | Same-page conflict resolution: `shallowest` or `deepest` |
| `--include-unindexed` | `false` | Save pages before the first bookmark as `Front Matter` |
| `--front-matter <POLICY>` | `keep` | Recognized front-matter policy: `keep` or `skip` |
| `--back-matter <POLICY>` | `keep` | Recognized back-matter policy: `keep` or `skip` |
| `--include <REGEX>` | — | Keep only sections matching `<REGEX>` |
| `--exclude <REGEX>` | — | Skip sections matching `<REGEX>` (overrides `--include`) |
| `-i, --ignore-case` | `false` | Case-insensitive matching for `--include` / `--exclude` |
| `--min-pages <N>` | `1` | Skip sections shorter than `<N>` pages |
| `--start-index <N>` | `0` | Starting numeric filename prefix (`00_...` vs `01_...`) |
| `--prefix-width <N>` | `auto` | Minimum zero-padded width for numeric prefix |
| `--no-clobber` | `false` | Abort with exit code `4` if any target file already exists |
| `--preserve-metadata` / `--no-metadata` | `preserve` | Copy `/Info` metadata and set section `/Title` |
| `--dry-run` | `false` | Preview split plan without creating directories or files |
| `--format <FORMAT>` | `text` | Output format: `text` or `json` |
| `-c, --config <FILE>` | — | Load preset options from `.toml`, `.json`, or `.yaml` (`CLI > Config > Default`) |
| `-q, --quiet` | `false` | Suppress non-error console output |
| `-v, --verbose` | `false` | Emit diagnostic logs to `stderr` |
| `--log-file <FILE>` | — | Append execution logs to `<FILE>` |

### Exit Codes

| Code | Meaning |
| :---: | :--- |
| `0` | Success (`split`, `--dry-run`, `inspect`, or `completions` completed) |
| `2` | Invalid CLI usage, invalid regex, or malformed config file |
| `3` | Input PDF missing, unreadable, encrypted, or corrupt |
| `4` | Output directory/file I/O error or `--no-clobber` collision |
| `5` | PDF has no outline or zero writable sections remain after filtering |

---

## Documentation

- **[How to Use & Cookbook (`docs/how-to-use.md`)](docs/how-to-use.md)** — Step-by-step workflows, O'Reilly book recipes, JSON scripting, and troubleshooting.
- **[CLI Requirements & Formal Spec (`docs/cli-requirements.md`)](docs/cli-requirements.md)** — Functional contract, architecture, and formal invariants `I1`–`I9`.
- **[Defect Analysis & Formal Verification Report (`docs/verification.md`)](docs/verification.md)** — Legacy defect root causes (`D-01`–`D-08`) and bounded model-checking proofs.

---

## Development & Verification

```bash
# Check formatting
cargo fmt --all -- --check

# Run Clippy with warnings denied
cargo clippy --all-targets -- -D warnings

# Run unit, integration, and 243,000-state formal verification tests
cargo test --all-targets
```

## License

MIT License — see [LICENSE](LICENSE) for details.
