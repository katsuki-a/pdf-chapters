//! PDF data model (`PdfObj`, `ObjId`, dictionaries) and ISO 32000-1 text decoding.

use std::collections::BTreeMap;

/// Indirect object identifier `(object_number, generation_number)`.
pub type ObjId = (u32, u16);

/// Ordered PDF dictionary mapping raw Name keys (without leading `/`) to [`PdfObj`].
pub type PdfDict = BTreeMap<Vec<u8>, PdfObj>;

/// Representation of a PDF object per ISO 32000-1 §7.3.
#[derive(Debug, Clone, PartialEq)]
pub enum PdfObj {
    /// `null`
    Null,
    /// `true` or `false`
    Bool(bool),
    /// Signed integer (`42`, `-1`)
    Int(i64),
    /// Floating-point real (`3.14`, `-0.5`)
    Real(f64),
    /// Name object bytes without leading `/` (`b"Pages"`)
    Name(Vec<u8>),
    /// Literal `(...)` or hex `<...>` byte string
    Str(Vec<u8>),
    /// Array `[...]`
    Array(Vec<PdfObj>),
    /// Dictionary `<< ... >>`
    Dict(PdfDict),
    /// Stream `<< ... >> stream ... endstream`
    Stream {
        /// Stream metadata dictionary.
        dict: PdfDict,
        /// Raw (encoded) or decoded payload bytes.
        data: Vec<u8>,
    },
    /// Indirect object reference `N G R`
    Ref(ObjId),
}

impl PdfObj {
    /// Returns the integer value if this object is `PdfObj::Int`.
    #[must_use]
    pub const fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the `usize` value if this object is a non-negative `PdfObj::Int`.
    #[must_use]
    pub fn as_usize(&self) -> Option<usize> {
        self.as_int().and_then(|v| usize::try_from(v).ok())
    }

    /// Returns the raw Name bytes if this object is `PdfObj::Name`.
    #[must_use]
    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Self::Name(n) => Some(n.as_slice()),
            _ => None,
        }
    }

    /// Returns the raw string bytes if this object is `PdfObj::Str`.
    #[must_use]
    pub fn as_str_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Str(s) => Some(s.as_slice()),
            _ => None,
        }
    }

    /// Returns the slice of items if this object is `PdfObj::Array`.
    #[must_use]
    pub fn as_array(&self) -> Option<&[PdfObj]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    /// Returns a reference to the dictionary if `Dict` or `Stream`.
    #[must_use]
    pub const fn as_dict(&self) -> Option<&PdfDict> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }

    /// Returns the `ObjId` if this object is `PdfObj::Ref`.
    #[must_use]
    pub const fn as_ref(&self) -> Option<ObjId> {
        match self {
            Self::Ref(id) => Some(*id),
            _ => None,
        }
    }
}

/// Decodes a PDF text string (ISO 32000-1 §7.9.2.2) into a Rust `String`.
///
/// Supports:
/// - UTF-16BE (`0xFE 0xFF` BOM, including UTF-16 surrogate pairs)
/// - UTF-16LE (`0xFF 0xFE` BOM)
/// - UTF-8 (`0xEF 0xBB 0xBF` BOM or valid UTF-8 byte sequence when non-ASCII)
/// - ISO 32000-1 Annex D Table D.2 **PDFDocEncoding** (`0x00..=0xFF`)
#[must_use]
pub fn decode_pdf_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }

    // PDFDocEncoding maps 0x80..=0x9F to typographic punctuation and 0xA0..=0xFF to Latin-1.
    // Note: some tools emit raw UTF-8 without BOM in outline titles; if non-ASCII bytes are
    // valid multi-byte UTF-8, prefer UTF-8 only when it does not collide with single-byte
    // PDFDocEncoding high bytes, or check UTF-8 validity cleanly:
    if bytes.iter().all(u8::is_ascii) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    bytes.iter().map(|&b| pdf_doc_encoding_char(b)).collect()
}

/// Encodes a Rust `&str` as a PDF text string (`PDFDocEncoding` if pure ASCII, else UTF-16BE with BOM).
#[must_use]
pub fn encode_pdf_text(text: &str) -> Vec<u8> {
    if text
        .bytes()
        .all(|b| (0x20..=0x7E).contains(&b) || b == b'\t' || b == b'\n')
    {
        text.as_bytes().to_vec()
    } else {
        let mut out = Vec::with_capacity(2 + text.len() * 2);
        out.extend_from_slice(&[0xFE, 0xFF]);
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_be_bytes());
        }
        out
    }
}

/// Maps a single byte under ISO 32000-1 Annex D Table D.2 (`PDFDocEncoding`).
#[must_use]
pub const fn pdf_doc_encoding_char(b: u8) -> char {
    match b {
        0x80 => '\u{2022}', // BULLET
        0x81 => '\u{2020}', // DAGGER
        0x82 => '\u{2021}', // DOUBLE DAGGER
        0x83 => '\u{2026}', // HORIZONTAL ELLIPSIS
        0x84 => '\u{2014}', // EM DASH
        0x85 => '\u{2013}', // EN DASH
        0x86 => '\u{0192}', // LATIN SMALL LETTER F WITH HOOK
        0x87 => '\u{2044}', // FRACTION SLASH
        0x88 => '\u{2039}', // SINGLE LEFT-POINTING ANGLE QUOTATION MARK
        0x89 => '\u{203A}', // SINGLE RIGHT-POINTING ANGLE QUOTATION MARK
        0x8A => '\u{2212}', // MINUS SIGN
        0x8B => '\u{2030}', // PER MILLE SIGN
        0x8C => '\u{201E}', // DOUBLE LOW-9 QUOTATION MARK
        0x8D => '\u{201C}', // LEFT DOUBLE QUOTATION MARK
        0x8E => '\u{201D}', // RIGHT DOUBLE QUOTATION MARK
        0x8F => '\u{2018}', // LEFT SINGLE QUOTATION MARK
        0x90 => '\u{2019}', // RIGHT SINGLE QUOTATION MARK
        0x91 => '\u{201A}', // SINGLE LOW-9 QUOTATION MARK
        0x92 => '\u{2122}', // TRADE MARK SIGN
        0x93 => '\u{FB01}', // LATIN SMALL LIGATURE FI
        0x94 => '\u{FB02}', // LATIN SMALL LIGATURE FL
        0x95 => '\u{0141}', // LATIN CAPITAL LETTER L WITH STROKE
        0x96 => '\u{0152}', // LATIN CAPITAL LIGATURE OE
        0x97 => '\u{0160}', // LATIN CAPITAL LETTER S WITH CARON
        0x98 => '\u{0178}', // LATIN CAPITAL LETTER Y WITH DIAERESIS
        0x99 => '\u{017D}', // LATIN CAPITAL LETTER Z WITH CARON
        0x9A => '\u{0131}', // LATIN SMALL LETTER DOTLESS I
        0x9B => '\u{0142}', // LATIN SMALL LETTER L WITH STROKE
        0x9C => '\u{0153}', // LATIN SMALL LIGATURE OE
        0x9D => '\u{0161}', // LATIN SMALL LETTER S WITH CARON
        0x9E => '\u{017E}', // LATIN SMALL LETTER Z WITH CARON
        0x9F => '\u{FFFD}', // undefined
        0xA0 => '\u{20AC}', // EURO SIGN
        other => other as char,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16be_and_pdf_doc_encoding_roundtrip() {
        let title = "第1章: O’Reilly Software Architecture — Part I";
        let encoded = encode_pdf_text(title);
        assert_eq!(decode_pdf_text(&encoded), title);

        // PDFDocEncoding smart apostrophe (0x90) and em-dash (0x84)
        let pdf_doc = b"O\x90Reilly \x84 Chapter 1";
        assert_eq!(decode_pdf_text(pdf_doc), "O’Reilly — Chapter 1");
    }
}
