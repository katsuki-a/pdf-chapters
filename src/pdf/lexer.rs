//! ISO 32000-1 §7.2–7.3 lexical analyzer and recursive PDF object parser.

use std::collections::BTreeMap;

use crate::error::AppError;
use crate::pdf::inflate::hex_nibble;
use crate::pdf::object::{ObjId, PdfDict, PdfObj};

/// Maximum nesting depth for arrays and dictionaries to prevent stack overflow on hostile inputs.
pub const MAX_PARSE_NESTING: usize = 128;

/// Function signature used to resolve indirect `/Length N G R` entries on PDF streams.
pub(crate) type LenResolverFn = fn(ObjId) -> Result<Option<usize>, AppError>;

/// Returns `true` for the six PDF white-space bytes (`NUL`, `HT`, `LF`, `FF`, `CR`, `SP`).
#[inline]
#[must_use]
pub const fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

/// Returns `true` for the ten PDF delimiter bytes.
#[inline]
#[must_use]
pub const fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

/// Byte cursor over a PDF buffer providing lossless tokenization and object parsing.
#[derive(Clone)]
pub struct PdfCursor<'a> {
    buf: &'a [u8],
    pub pos: usize,
}

impl<'a> PdfCursor<'a> {
    /// Creates a new cursor starting at `pos`.
    #[must_use]
    pub const fn new(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }

    /// Returns the underlying buffer slice.
    #[must_use]
    pub const fn buffer(&self) -> &'a [u8] {
        self.buf
    }

    /// Returns `true` when at or past the end of the buffer.
    #[inline]
    #[must_use]
    pub const fn is_eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// Peeks the current byte without advancing.
    #[inline]
    #[must_use]
    pub fn peek(&self) -> Option<u8> {
        self.buf.get(self.pos).copied()
    }

    /// Skips PDF whitespace and `% ... EOL` comments.
    pub fn skip_ws_and_comments(&mut self) {
        while let Some(b) = self.peek() {
            if is_pdf_whitespace(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' {
                        break;
                    }
                    if c == b'\r' {
                        if self.peek() == Some(b'\n') {
                            self.pos += 1;
                        }
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    /// Reads the next regular token (up to whitespace or delimiter).
    pub fn read_regular_token(&mut self) -> Option<&'a [u8]> {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if is_pdf_whitespace(b) || is_pdf_delimiter(b) {
                break;
            }
            self.pos += 1;
        }
        if self.pos > start {
            Some(&self.buf[start..self.pos])
        } else {
            None
        }
    }

    /// Parses an indirect object header `N G obj` and its body object, returning `(ObjId, PdfObj)`.
    ///
    /// `resolve_len` is used when a stream dictionary specifies an indirect `/Length N G R`.
    pub fn parse_indirect_object<F>(&mut self, resolve_len: &F) -> Result<(ObjId, PdfObj), AppError>
    where
        F: Fn(ObjId) -> Result<Option<usize>, AppError>,
    {
        let obj_tok = self.read_regular_token().ok_or_else(|| {
            AppError::InputPdf(format!(
                "expected object number at byte offset {}",
                self.pos
            ))
        })?;
        let gen_tok = self.read_regular_token().ok_or_else(|| {
            AppError::InputPdf(format!(
                "expected generation number at byte offset {}",
                self.pos
            ))
        })?;
        let kw = self.read_regular_token().ok_or_else(|| {
            AppError::InputPdf(format!(
                "expected 'obj' keyword at byte offset {}",
                self.pos
            ))
        })?;
        if kw != b"obj" {
            return Err(AppError::InputPdf(format!(
                "expected 'obj' keyword at offset {}, found '{}'",
                self.pos,
                String::from_utf8_lossy(kw)
            )));
        }

        let obj_num = parse_ascii_u32(obj_tok).ok_or_else(|| {
            AppError::InputPdf(format!(
                "invalid object number '{}'",
                String::from_utf8_lossy(obj_tok)
            ))
        })?;
        let gen_num = parse_ascii_u16(gen_tok).ok_or_else(|| {
            AppError::InputPdf(format!(
                "invalid generation number '{}'",
                String::from_utf8_lossy(gen_tok)
            ))
        })?;

        let val = self.parse_object_with_streams(0, Some(resolve_len))?;
        Ok(((obj_num, gen_num), val))
    }

    /// Parses a standalone direct PDF object (without stream body attachment), e.g. inside `/ObjStm`.
    pub fn parse_direct_object(&mut self) -> Result<PdfObj, AppError> {
        let none_resolver: Option<&LenResolverFn> = None;
        self.parse_object_with_streams(0, none_resolver)
    }

    /// Parses a PDF object at the current cursor position.
    pub fn parse_object_with_streams<F>(
        &mut self,
        depth: usize,
        resolve_len: Option<&F>,
    ) -> Result<PdfObj, AppError>
    where
        F: Fn(ObjId) -> Result<Option<usize>, AppError>,
    {
        if depth > MAX_PARSE_NESTING {
            return Err(AppError::InputPdf(
                "PDF object nesting exceeds maximum safe depth".to_string(),
            ));
        }

        self.skip_ws_and_comments();
        let b = self.peek().ok_or_else(|| {
            AppError::InputPdf("unexpected EOF while parsing PDF object".to_string())
        })?;

        match b {
            b'/' => self.parse_name(),
            b'(' => self.parse_literal_string(),
            b'<' => {
                if self.buf.get(self.pos + 1) == Some(&b'<') {
                    let dict = self.parse_dict(depth + 1, resolve_len)?;
                    if let Some(resolver) = resolve_len {
                        let saved = self.pos;
                        self.skip_ws_and_comments();
                        if self.buf[self.pos..].starts_with(b"stream") {
                            let after_kw = self.pos + 6;
                            if matches!(self.buf.get(after_kw), Some(b'\r' | b'\n' | b' ')) {
                                self.pos = after_kw;
                                let data = self.read_stream_body(&dict, resolver)?;
                                return Ok(PdfObj::Stream { dict, data });
                            }
                        }
                        self.pos = saved;
                    }
                    Ok(PdfObj::Dict(dict))
                } else {
                    self.parse_hex_string()
                }
            }
            b'[' => self.parse_array(depth + 1, resolve_len),
            _ => self.parse_number_keyword_or_ref(),
        }
    }

    fn parse_name(&mut self) -> Result<PdfObj, AppError> {
        self.pos += 1; // skip '/'
        let mut name = Vec::new();
        while let Some(b) = self.peek() {
            if is_pdf_whitespace(b) || is_pdf_delimiter(b) {
                break;
            }
            self.pos += 1;
            if b == b'#' {
                let h1 = self.peek().and_then(hex_nibble);
                let h2 = self.buf.get(self.pos + 1).copied().and_then(hex_nibble);
                if let (Some(n1), Some(n2)) = (h1, h2) {
                    self.pos += 2;
                    name.push((n1 << 4) | n2);
                    continue;
                }
            }
            name.push(b);
        }
        Ok(PdfObj::Name(name))
    }

    fn parse_literal_string(&mut self) -> Result<PdfObj, AppError> {
        self.pos += 1; // skip '('
        let mut out = Vec::new();
        let mut paren_depth: usize = 1;

        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'(' => {
                    paren_depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        return Ok(PdfObj::Str(out));
                    }
                    out.push(b')');
                }
                b'\\' => {
                    let Some(esc) = self.peek() else {
                        break;
                    };
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            // Line continuation `\<CR>` or `\<CR><LF>`
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {
                            // Line continuation `\<LF>`
                        }
                        b'0'..=b'7' => {
                            let mut val = u16::from(esc - b'0');
                            for _ in 0..2 {
                                if let Some(d @ b'0'..=b'7') = self.peek() {
                                    self.pos += 1;
                                    val = (val << 3) | u16::from(d - b'0');
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    // Unescaped CR or CRLF inside literal string normalizes to LF per ISO 32000-1 §7.3.4.2.
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }

        Err(AppError::InputPdf(
            "unterminated literal string in PDF".to_string(),
        ))
    }

    fn parse_hex_string(&mut self) -> Result<PdfObj, AppError> {
        self.pos += 1; // skip '<'
        let mut out = Vec::new();
        let mut high: Option<u8> = None;

        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'>' {
                if let Some(hi) = high {
                    out.push(hi << 4);
                }
                return Ok(PdfObj::Str(out));
            }
            if is_pdf_whitespace(b) {
                continue;
            }
            let nib = hex_nibble(b).ok_or_else(|| {
                AppError::InputPdf(format!("invalid character {b:#04x} in PDF hex string"))
            })?;
            if let Some(hi) = high.take() {
                out.push((hi << 4) | nib);
            } else {
                high = Some(nib);
            }
        }

        Err(AppError::InputPdf(
            "unterminated hex string in PDF".to_string(),
        ))
    }

    fn parse_array<F>(&mut self, depth: usize, resolve_len: Option<&F>) -> Result<PdfObj, AppError>
    where
        F: Fn(ObjId) -> Result<Option<usize>, AppError>,
    {
        self.pos += 1; // skip '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => {
                    return Err(AppError::InputPdf("unterminated PDF array '['".to_string()));
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(PdfObj::Array(items));
                }
                Some(_) => {
                    items.push(self.parse_object_with_streams(depth, resolve_len)?);
                }
            }
        }
    }

    pub(crate) fn parse_dict<F>(
        &mut self,
        depth: usize,
        resolve_len: Option<&F>,
    ) -> Result<PdfDict, AppError>
    where
        F: Fn(ObjId) -> Result<Option<usize>, AppError>,
    {
        self.pos += 2; // skip '<<'
        let mut dict: PdfDict = BTreeMap::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => {
                    return Err(AppError::InputPdf(
                        "unterminated PDF dictionary '<<'".to_string(),
                    ));
                }
                Some(b'>') if self.buf.get(self.pos + 1) == Some(&b'>') => {
                    self.pos += 2;
                    return Ok(dict);
                }
                Some(b'/') => {
                    let PdfObj::Name(key) = self.parse_name()? else {
                        unreachable!()
                    };
                    let val = self.parse_object_with_streams(depth, resolve_len)?;
                    // Per ISO 32000-1 §7.3.7, a dictionary entry whose value is `null`
                    // is equivalent to an absent entry, though keeping or ignoring it works;
                    // we store non-Null values cleanly (and overwrite duplicates as required).
                    if val != PdfObj::Null {
                        dict.insert(key, val);
                    }
                }
                Some(other) => {
                    return Err(AppError::InputPdf(format!(
                        "expected '/Name' or '>>' inside PDF dictionary at offset {}, found {other:#04x}",
                        self.pos
                    )));
                }
            }
        }
    }

    fn read_stream_body<F>(&mut self, dict: &PdfDict, resolve_len: &F) -> Result<Vec<u8>, AppError>
    where
        F: Fn(ObjId) -> Result<Option<usize>, AppError>,
    {
        // Per ISO 32000-1 §7.3.8.1, `stream` is followed by either CRLF or LF
        // (some non-strict generators emit optional spaces before CRLF/LF).
        while self.peek() == Some(b' ') {
            self.pos += 1;
        }
        if self.peek() == Some(b'\r') {
            self.pos += 1;
            if self.peek() == Some(b'\n') {
                self.pos += 1;
            }
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        }

        let declared_len: Option<usize> = match dict.get(b"Length".as_slice()) {
            Some(PdfObj::Int(n)) => usize::try_from(*n).ok(),
            Some(PdfObj::Ref(id)) => resolve_len(*id)?,
            _ => None,
        };

        let start = self.pos;
        if let Some(len) = declared_len {
            if let Some(end) = start.checked_add(len) {
                if end <= self.buf.len() {
                    // Verify `endstream` follows (ignoring optional EOL).
                    let mut check = Self::new(self.buf, end);
                    check.skip_ws_and_comments();
                    if self.buf[check.pos..].starts_with(b"endstream") {
                        self.pos = check.pos + b"endstream".len();
                        return Ok(self.buf[start..end].to_vec());
                    }
                }
            }
        }

        // Fallback scan for `endstream` marker when `/Length` was slightly off.
        if let Some(rel_end) = find_subslice(&self.buf[start..], b"endstream") {
            let mut raw_end = start + rel_end;
            if raw_end > start && self.buf[raw_end - 1] == b'\n' {
                raw_end -= 1;
                if raw_end > start && self.buf[raw_end - 1] == b'\r' {
                    raw_end -= 1;
                }
            } else if raw_end > start && self.buf[raw_end - 1] == b'\r' {
                raw_end -= 1;
            }
            self.pos = start + rel_end + b"endstream".len();
            return Ok(self.buf[start..raw_end].to_vec());
        }

        Err(AppError::InputPdf(
            "unterminated PDF stream (missing 'endstream')".to_string(),
        ))
    }

    fn parse_number_keyword_or_ref(&mut self) -> Result<PdfObj, AppError> {
        let tok = self.read_regular_token().ok_or_else(|| {
            AppError::InputPdf(format!("unexpected token at byte offset {}", self.pos))
        })?;

        match tok {
            b"true" => return Ok(PdfObj::Bool(true)),
            b"false" => return Ok(PdfObj::Bool(false)),
            b"null" => return Ok(PdfObj::Null),
            _ => {}
        }

        // Check if this is an indirect reference `N G R`!
        if let Some(obj_num) = parse_ascii_u32(tok) {
            let saved = self.pos;
            if let Some(gen_tok) = self.read_regular_token() {
                if let Some(gen_num) = parse_ascii_u16(gen_tok) {
                    if let Some(r_tok) = self.read_regular_token() {
                        if r_tok == b"R" {
                            return Ok(PdfObj::Ref((obj_num, gen_num)));
                        }
                    }
                }
            }
            self.pos = saved;
            return Ok(PdfObj::Int(i64::from(obj_num)));
        }

        let s = std::str::from_utf8(tok).map_err(|_| {
            AppError::InputPdf("non-ASCII token where number or keyword expected".to_string())
        })?;

        if !s.contains('.') {
            if let Ok(int_val) = s.parse::<i64>() {
                return Ok(PdfObj::Int(int_val));
            }
        }
        if let Ok(real_val) = s.parse::<f64>() {
            if real_val.is_finite() {
                return Ok(PdfObj::Real(real_val));
            }
        }

        Err(AppError::InputPdf(format!(
            "unrecognized PDF token '{s}' at offset {}",
            self.pos
        )))
    }
}

#[must_use]
pub(crate) fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse::<u32>().ok()
}

#[must_use]
pub(crate) fn parse_ascii_u16(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse::<u16>().ok()
}

#[must_use]
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[must_use]
pub(crate) fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}
