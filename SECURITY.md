# Security Policy

## Supported Versions

Security fixes are applied to the latest `1.x` release on the `main` branch.

| Version | Supported |
| :--- | :---: |
| `1.0.x` (`main`) | :white_check_mark: |
| `< 1.0` (legacy Python) | :x: |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, report vulnerabilities privately using **[GitHub Private Vulnerability Reporting](https://github.com/katsuki-a/pdf-splitter/security/advisories/new)**.

When reporting, please include:
- Affected version or commit SHA
- Minimal reproduction steps or proof-of-concept PDF (without sensitive data)
- Impact assessment (e.g., denial-of-service, memory exhaustion, path traversal)

We aim to acknowledge reports within **72 hours** and provide a remediation timeline after triage.

## Built-in Security Design

`pdf-splitter` processes untrusted PDF files defensively by design:
- **Memory Safety**: `#![forbid(unsafe_code)]` across the entire Rust crate with zero external runtime dependencies.
- **Decompression Bomb Protection**: `FlateDecode` streams are hard-capped at `256 MiB` (`MAX_DECOMPRESSED_BYTES`).
- **Cycle & Recursion Guards**: `/Pages`, `/Outlines`, `/Names` trees, `/Prev` xref chains, and nested PDF objects enforce explicit cycle detection and maximum nesting depth (`MAX_PARSE_NESTING = 128`).
- **ReDoS Immunity**: `--include` and `--exclude` regular expressions execute on a linear-time $O(|w| \cdot |Q|)$ Thompson NFA engine with bounded state limits.
- **Path Traversal & Filesystem Safety**: Bookmark-derived filenames pass through an idempotent, formally verified sanitizer (`src/sanitize.rs`) that strips path separators, control bytes, trailing dots/spaces, `.` / `..`, Windows reserved device names, and >200-byte stems, combined with atomic sibling temp-file writes and `--no-clobber`.
