//! Safe, idempotent, cross-platform filename sanitization.
//!
//! Eliminates path separators, ASCII/Unicode control characters, Windows illegal
//! characters, trailing dots/spaces, `.` / `..` traversal components, Windows
//! reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`), and
//! UTF-8 byte-length overflows while preserving exact parity with the Python
//! implementation on normal bookmark titles.

/// Maximum UTF-8 byte length of the sanitized title stem (before `<index>_` and `.pdf`),
/// ensuring the full filename easily fits inside the 255-byte limit of ext4/APFS/NTFS.
pub const MAX_SANITIZED_BYTES: usize = 200;

/// Internal pre-prefix byte cap (`MAX_SANITIZED_BYTES - 1`) so that prepending `'_'`
/// to a Windows reserved device name can never exceed [`MAX_SANITIZED_BYTES`] and
/// preserves exact idempotence (`sanitize(sanitize(s)) == sanitize(s)`).
const TRUNCATE_CAP_BYTES: usize = MAX_SANITIZED_BYTES - 1;

/// Returns `true` if `ch` is illegal in cross-platform filenames or is a control character.
#[inline]
#[must_use]
pub fn is_illegal_filename_char(ch: char) -> bool {
    matches!(ch, '\\' | '/' | '*' | '?' | ':' | '"' | '<' | '>' | '|') || ch.is_control()
}

/// Returns `true` if `stem` (case-insensitively, before any `.` extension) is a
/// Windows reserved DOS device name.
#[must_use]
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "COM\u{00B9}"
            | "COM\u{00B2}"
            | "COM\u{00B3}"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT\u{00B9}"
            | "LPT\u{00B2}"
            | "LPT\u{00B3}"
    )
}

/// Sanitizes an arbitrary PDF bookmark title into a safe, portable filename stem.
///
/// # Formal Guarantees
/// - Non-empty result (`!result.is_empty()`).
/// - UTF-8 byte length `<= MAX_SANITIZED_BYTES`.
/// - Free of `/`, `\`, `*`, `?`, `:`, `"`, `<`, `>`, `|`, NUL, and all control chars.
/// - Never `.` or `..`, never ends with `' '` or `'.'`, and never a bare Windows
///   reserved device name.
/// - Strictly idempotent: `sanitize_filename(&sanitize_filename(x)) == sanitize_filename(x)`.
#[must_use]
pub fn sanitize_filename(filename: &str) -> String {
    // 1. Replace illegal & control characters with '_'.
    let mut cleaned = String::with_capacity(filename.len().min(TRUNCATE_CAP_BYTES));
    for ch in filename.chars() {
        let mapped = if is_illegal_filename_char(ch) {
            '_'
        } else {
            ch
        };
        // 2. Truncate cleanly at UTF-8 char boundary <= TRUNCATE_CAP_BYTES.
        if cleaned.len() + mapped.len_utf8() > TRUNCATE_CAP_BYTES {
            break;
        }
        cleaned.push(mapped);
    }

    // 3. Strip trailing ASCII spaces and dots (unsafe on Windows/Explorer and avoids "." / "..").
    let trimmed_len = cleaned.trim_end_matches([' ', '.']).len();
    cleaned.truncate(trimmed_len);

    // 4. Fallback for empty / whitespace-only / dot-only titles, and guard Windows device names.
    if cleaned.is_empty() {
        return String::from("untitled");
    }

    if is_windows_reserved_name(&cleaned) {
        let mut safe = String::with_capacity(cleaned.len() + 1);
        safe.push('_');
        safe.push_str(&cleaned);
        return safe;
    }

    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python_reference_cases() {
        assert_eq!(sanitize_filename("NormalFilename"), "NormalFilename");
        assert_eq!(
            sanitize_filename("Filename with spaces"),
            "Filename with spaces"
        );
        assert_eq!(
            sanitize_filename("Chapter: 1/2 \"Introduction\""),
            "Chapter_ 1_2 _Introduction_"
        );
        assert_eq!(
            sanitize_filename("Part 1: The Beginning?"),
            "Part 1_ The Beginning_"
        );
    }

    #[test]
    fn handles_hazardous_edge_cases() {
        assert_eq!(sanitize_filename(""), "untitled");
        assert_eq!(sanitize_filename("   "), "untitled");
        assert_eq!(sanitize_filename("."), "untitled");
        assert_eq!(sanitize_filename(".."), "untitled");
        assert_eq!(sanitize_filename("... . "), "untitled");
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("con.txt"), "_con.txt");
        assert_eq!(sanitize_filename("lpt9"), "_lpt9");
        assert_eq!(sanitize_filename("Line1\nLine2\r\0"), "Line1_Line2__");
    }
}
