# `pdf-chapters` Options, JSON Schemas & Config Reference

Load this reference on demand when constructing advanced filter invocations, parsing `--format json` output, authoring `.toml`/`.yaml`/`.json` config files, or diagnosing non-zero exit codes.

## 1. Subcommands & Flag Summary

```text
pdf-chapters [OPTIONS] <INPUT_FILE>
pdf-chapters split [OPTIONS] <INPUT_FILE>
pdf-chapters inspect [-d <N>] [--format text|json] <INPUT_FILE>
pdf-chapters completions <bash|zsh|fish|powershell>
```

| Flag | Config Key | Default | Notes |
| :--- | :--- | :---: | :--- |
| `-o, --output <DIR>` | `output_dir` | `<stem>_split` | Created only when writing files (never during `--dry-run`). |
| `-d, --max-depth <N>` | `max_depth` | `1` | 1-indexed depth cap (`1` = top-level, `2` = Part + Chapter). Must be `>= 1`. |
| `--all-depths` | `all_depths` | `false` | Overrides `--max-depth` to include all bookmark depths. |
| `--same-page <POLICY>` | `same_page` | `shallowest` | `shallowest` (top ancestor wins) or `deepest` (most specific child within `max_depth` wins). |
| `--include-unindexed` | `include_unindexed` | `false` | Emits `[0, first_bookmark_page)` as `Front Matter`. |
| `--front-matter <POLICY>` | `front_matter` | `keep` | `keep` or `skip` (Cover, TOC, Preface, Foreword, Copyright, etc. prior to first body chapter). |
| `--back-matter <POLICY>` | `back_matter` | `keep` | `keep` or `skip` (Index, Colophon, Glossary, About the Author(s), Bibliography). |
| `--include <REGEX>` | `include` | — | Linear-time Thompson NFA regex; unanchored unless `^` / `$` used. |
| `--exclude <REGEX>` | `exclude` | — | Linear-time Thompson NFA regex; **takes precedence over `--include`**. |
| `-i, --ignore-case` | `ignore_case` | `false` | Case-insensitive matching for `--include` and `--exclude`. |
| `--min-pages <N>` | `min_pages` | `1` | Skips sections with `< N` pages (useful to skip 1-page Part divider sheets). |
| `--start-index <N>` | `start_index` | `0` | First numeric filename prefix (`0` -> `00_`, `1` -> `01_`). |
| `--prefix-width <N>` | `prefix_width` | `auto` | Zero-padded width (`auto` uses `max(2, digits(max_index))`). |
| `--no-clobber` / `--overwrite` | `no_clobber` | `false` | `--no-clobber` aborts before writing if any planned output PDF already exists. |
| `--preserve-metadata` / `--no-metadata` | `preserve_metadata` | `true` | Copies `/Info` metadata and sets `/Title` to the section title. |
| `--format <FORMAT>` | `format` | `text` | `text` or `json`. |
| `-c, --config <FILE>` | — | — | Supports `.toml`, `.yaml`/`.yml`, and `.json`. Precedence: `CLI > Config > Default`. |
| `-q, --quiet` / `-v, --verbose` | — | `false` | Console verbosity (`--verbose` logs diagnostics to `stderr`). |
| `--log-file <FILE>` | — | — | Appends `[INFO]` execution trace lines to `<FILE>`. |

---

## 2. `--format json` Output Schemas

### `inspect --format json`

```json
{
  "input_file": "book.pdf",
  "total_pages": 320,
  "title": "Fundamentals of Software Architecture",
  "author": "Mark Richards",
  "outline": [
    { "title": "Preface", "depth": 1, "page": 3, "kind": "front_matter" },
    { "title": "Part I", "depth": 1, "page": 15, "kind": "body" },
    { "title": "Chapter 1", "depth": 2, "page": 15, "kind": "body" },
    { "title": "Index", "depth": 1, "page": 305, "kind": "back_matter" }
  ]
}
```

### `split --format json` (and `--dry-run --format json`)

All `start_page` and `end_page` values in JSON output are **1-based inclusive** (`pages start_page..=end_page`, matching `page_count = end_page - start_page + 1`).

```json
{
  "input_file": "book.pdf",
  "output_dir": "book_split",
  "total_pages": 320,
  "dry_run": true,
  "written_count": 2,
  "skipped_count": 2,
  "sections": [
    {
      "index": 1,
      "title": "Preface",
      "depth": 1,
      "kind": "front_matter",
      "start_page": 3,
      "end_page": 14,
      "page_count": 12,
      "output_filename": "01_Preface.pdf",
      "writable": false,
      "skip_reason": "excluded by front-matter policy (skip)"
    }
  ]
}
```

---

## 3. Exit Code Recovery Matrix

| Exit Code | Enum | Diagnosis & Recovery Action |
| :---: | :--- | :--- |
| `0` | `Ok` | Completed cleanly. |
| `2` | `Usage` | Invalid CLI flag, regex syntax error, or unknown config key. Inspect `stderr` and fix invocation. |
| `3` | `InputPdf` | Missing file, corrupt PDF, or `/Encrypt` present. Verify path or decrypt with `qpdf --decrypt`. |
| `4` | `OutputIo` | Output path unwritable or `--no-clobber` detected an existing target PDF. Choose a clean `-o` directory or pass `--overwrite`. |
| `5` | `NoSections` | PDF lacks `/Outlines` or all sections were skipped by filters. Run `pdf-chapters inspect --format json <file>` to inspect available bookmarks. |
