//! Pure safe Rust implementation of PDF stream filters:
//! - `FlateDecode` (RFC 1950 zlib + RFC 1951 raw DEFLATE, plus PNG/TIFF `/Predictor` unfiltering)
//! - `ASCIIHexDecode`
//! - `ASCII85Decode`
//! - Uncompressed zlib encoder for deterministic `/FlateDecode` test fixtures.

use crate::error::AppError;

/// Upper bound on single-stream decompression (256 MiB) to guard against zip bombs.
pub const MAX_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

/// Parameters extracted from a PDF stream's `/DecodeParms` dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PredictorParams {
    /// `/Predictor`: `1` = None, `2` = TIFF 2, `10..=15` = PNG predictors.
    pub predictor: i64,
    /// `/Colors`: number of interleaved color components per sample (default `1`).
    pub colors: usize,
    /// `/BitsPerComponent`: bits per component (default `8`).
    pub bits_per_component: usize,
    /// `/Columns`: samples per row (default `1`).
    pub columns: usize,
}

impl Default for PredictorParams {
    fn default() -> Self {
        Self {
            predictor: 1,
            colors: 1,
            bits_per_component: 8,
            columns: 1,
        }
    }
}

/// Decompresses a zlib-wrapped (RFC 1950) or raw DEFLATE (RFC 1951) byte slice.
///
/// Many real-world PDF generators occasionally emit raw DEFLATE streams without a
/// 2-byte zlib header or omit trailing Adler-32 bytes; this decoder handles standard
/// RFC 1950 first and cleanly falls back to raw RFC 1951 when appropriate.
pub fn flate_decompress(input: &[u8]) -> Result<Vec<u8>, AppError> {
    let trimmed = trim_trailing_whitespace(input);
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if looks_like_zlib_header(trimmed) {
        if let Ok(out) = inflate_zlib(trimmed) {
            return Ok(out);
        }
    }

    inflate_raw(trimmed)
}

fn trim_trailing_whitespace(mut data: &[u8]) -> &[u8] {
    while let Some(&last) = data.last() {
        if matches!(last, b'\r' | b'\n' | b' ' | 0) {
            // Do not trim 0 blindly as valid deflate streams may end with 0x00;
            // only trim CR/LF whitespace added before `endstream`.
            if last == 0 {
                break;
            }
            data = &data[..data.len() - 1];
        } else {
            break;
        }
    }
    data
}

fn looks_like_zlib_header(data: &[u8]) -> bool {
    if data.len() < 2 {
        return false;
    }
    let cmf = u16::from(data[0]);
    let flg = u16::from(data[1]);
    let cm = cmf & 0x0F;
    let cinfo = (cmf >> 4) & 0x0F;
    let fdict = (flg >> 5) & 1;
    cm == 8 && cinfo <= 7 && fdict == 0 && ((cmf << 8) | flg) % 31 == 0
}

fn inflate_zlib(data: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut reader = BitReader::new(&data[2..]);
    let out = inflate_stream(&mut reader)?;
    reader.align_to_byte();
    // Verify Adler-32 checksum if all 4 footer bytes are present.
    if reader.remaining_bytes() >= 4 {
        let b0 = u32::from(reader.read_aligned_byte()?);
        let b1 = u32::from(reader.read_aligned_byte()?);
        let b2 = u32::from(reader.read_aligned_byte()?);
        let b3 = u32::from(reader.read_aligned_byte()?);
        let expected = (b0 << 24) | (b1 << 16) | (b2 << 8) | b3;
        let actual = adler32(&out);
        if expected != actual {
            return Err(AppError::InputPdf(format!(
                "FlateDecode Adler-32 mismatch (expected {expected:#010x}, got {actual:#010x})"
            )));
        }
    }
    Ok(out)
}

fn inflate_raw(data: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut reader = BitReader::new(data);
    inflate_stream(&mut reader)
}

/// Computes the RFC 1950 Adler-32 checksum of `data`.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD_ADLER;
        s2 %= MOD_ADLER;
    }
    (s2 << 16) | s1
}

/// Encodes `data` into a valid RFC 1950 zlib stream using stored (type 0) blocks.
/// Used by test fixtures to construct genuine `/FlateDecode` `/XRef` and `/ObjStm` streams.
#[must_use]
pub fn zlib_compress_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + (data.len() / 65_535 + 1) * 5 + 6);
    // CMF = 0x78 (Deflate, 32K window), FLG = 0x01 ((0x7801 % 31) == 0).
    out.push(0x78);
    out.push(0x01);

    if data.is_empty() {
        out.push(0x01); // BFINAL=1, BTYPE=00
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        let chunks: Vec<&[u8]> = data.chunks(65_535).collect();
        for (idx, chunk) in chunks.iter().enumerate() {
            let is_last = idx + 1 == chunks.len();
            out.push(u8::from(is_last)); // BFINAL in bit 0, BTYPE=00 in bits 1..2
            let len = u16::try_from(chunk.len()).unwrap_or(u16::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }

    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn ensure_bits(&mut self, needed: u8) -> Result<(), AppError> {
        while self.bit_count < needed {
            if self.pos >= self.data.len() {
                return Err(AppError::InputPdf(
                    "unexpected end of FlateDecode stream".to_string(),
                ));
            }
            self.bit_buf |= u64::from(self.data[self.pos]) << self.bit_count;
            self.pos += 1;
            self.bit_count += 8;
        }
        Ok(())
    }

    #[inline]
    fn read_bits(&mut self, count: u8) -> Result<u32, AppError> {
        if count == 0 {
            return Ok(0);
        }
        self.ensure_bits(count)?;
        let mask = (1u64 << count) - 1;
        let val = (self.bit_buf & mask) as u32;
        self.bit_buf >>= count;
        self.bit_count -= count;
        Ok(val)
    }

    fn align_to_byte(&mut self) {
        let discard = self.bit_count % 8;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
    }

    fn remaining_bytes(&self) -> usize {
        (self.data.len() - self.pos) + usize::from(self.bit_count / 8)
    }

    fn read_aligned_byte(&mut self) -> Result<u8, AppError> {
        self.align_to_byte();
        if self.bit_count >= 8 {
            let b = (self.bit_buf & 0xFF) as u8;
            self.bit_buf >>= 8;
            self.bit_count -= 8;
            Ok(b)
        } else if self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            Ok(b)
        } else {
            Err(AppError::InputPdf(
                "unexpected end of aligned FlateDecode block".to_string(),
            ))
        }
    }
}

/// Canonical Huffman decoder built from code lengths (`0..=15`).
struct HuffmanTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
    max_bits: u8,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, AppError> {
        let mut counts = [0u16; 16];
        let mut max_bits = 0u8;
        for &len in lengths {
            if len > 15 {
                return Err(AppError::InputPdf(
                    "invalid Huffman code length > 15".to_string(),
                ));
            }
            if len > 0 {
                counts[usize::from(len)] += 1;
                if len > max_bits {
                    max_bits = len;
                }
            }
        }

        // Verify tree is not oversubscribed.
        let mut left = 1i32;
        for &count in counts.iter().skip(1) {
            left <<= 1;
            left -= i32::from(count);
            if left < 0 {
                return Err(AppError::InputPdf(
                    "oversubscribed Huffman tree in FlateDecode stream".to_string(),
                ));
            }
        }

        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..=15 {
            offsets[bits] = total;
            total += counts[bits];
        }

        let mut symbols = vec![0u16; usize::from(total)];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let slot = usize::from(offsets[usize::from(len)]);
                symbols[slot] = u16::try_from(sym)
                    .map_err(|_| AppError::InputPdf("Huffman symbol overflow".to_string()))?;
                offsets[usize::from(len)] += 1;
            }
        }

        Ok(Self {
            counts,
            symbols,
            max_bits,
        })
    }

    fn fixed_lit_len() -> Result<Self, AppError> {
        let mut lengths = vec![0u8; 288];
        lengths[0..=143].fill(8);
        lengths[144..=255].fill(9);
        lengths[256..=279].fill(7);
        lengths[280..=287].fill(8);
        Self::from_lengths(&lengths)
    }

    fn fixed_dist() -> Result<Self, AppError> {
        let lengths = vec![5u8; 32];
        Self::from_lengths(&lengths)
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, AppError> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;

        for bits in 1..=usize::from(self.max_bits) {
            let bit = reader.read_bits(1)? as i32;
            code |= bit;
            let count = i32::from(self.counts[bits]);
            if code - count < first {
                let sym_idx = index + usize::try_from(code - first).unwrap_or(0);
                return Ok(self.symbols[sym_idx]);
            }
            index += usize::try_from(count).unwrap_or(0);
            first += count;
            first <<= 1;
            code <<= 1;
        }

        Err(AppError::InputPdf(
            "invalid Huffman code in FlateDecode stream".to_string(),
        ))
    }
}

fn push_checked(out: &mut Vec<u8>, byte: u8) -> Result<(), AppError> {
    if out.len() >= MAX_DECOMPRESSED_BYTES {
        return Err(AppError::InputPdf(
            "decompressed stream exceeds 256 MiB safety limit".to_string(),
        ));
    }
    out.push(byte);
    Ok(())
}

fn inflate_stream(reader: &mut BitReader<'_>) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::new();
    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;

        match btype {
            0 => {
                // Stored (uncompressed) block.
                reader.align_to_byte();
                let lo = u16::from(reader.read_aligned_byte()?);
                let hi = u16::from(reader.read_aligned_byte()?);
                let len = lo | (hi << 8);
                let nlo = u16::from(reader.read_aligned_byte()?);
                let nhi = u16::from(reader.read_aligned_byte()?);
                let nlen = nlo | (nhi << 8);
                if len != !nlen {
                    return Err(AppError::InputPdf(
                        "corrupt stored block length complement in FlateDecode".to_string(),
                    ));
                }
                if out.len() + usize::from(len) > MAX_DECOMPRESSED_BYTES {
                    return Err(AppError::InputPdf(
                        "decompressed stream exceeds 256 MiB safety limit".to_string(),
                    ));
                }
                out.reserve(usize::from(len));
                for _ in 0..len {
                    out.push(reader.read_aligned_byte()?);
                }
            }
            1 => {
                let lit_len = HuffmanTable::fixed_lit_len()?;
                let dist = HuffmanTable::fixed_dist()?;
                decode_compressed_block(reader, &lit_len, &dist, &mut out)?;
            }
            2 => {
                let (lit_len, dist) = read_dynamic_tables(reader)?;
                decode_compressed_block(reader, &lit_len, &dist, &mut out)?;
            }
            _ => {
                return Err(AppError::InputPdf(
                    "invalid DEFLATE block type 3".to_string(),
                ));
            }
        }

        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

fn read_dynamic_tables(
    reader: &mut BitReader<'_>,
) -> Result<(HuffmanTable, HuffmanTable), AppError> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;

    if hlit > 286 || hdist > 30 {
        return Err(AppError::InputPdf(
            "invalid dynamic Huffman table counts".to_string(),
        ));
    }

    let mut code_len_lengths = [0u8; 19];
    for &slot in ORDER.iter().take(hclen) {
        code_len_lengths[slot] = reader.read_bits(3)? as u8;
    }
    let code_len_table = HuffmanTable::from_lengths(&code_len_lengths)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = code_len_table.decode(reader)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths.last().ok_or_else(|| {
                    AppError::InputPdf("Huffman repeat code 16 with no previous length".to_string())
                })?;
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(AppError::InputPdf(
                        "Huffman code length repeat overflow".to_string(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(AppError::InputPdf(
                        "Huffman zero repeat 17 overflow".to_string(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return Err(AppError::InputPdf(
                        "Huffman zero repeat 18 overflow".to_string(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => {
                return Err(AppError::InputPdf(
                    "invalid code-length symbol in dynamic Huffman header".to_string(),
                ));
            }
        }
    }

    let lit_len = HuffmanTable::from_lengths(&lengths[..hlit])?;
    let dist = HuffmanTable::from_lengths(&lengths[hlit..])?;
    Ok((lit_len, dist))
}

fn decode_compressed_block(
    reader: &mut BitReader<'_>,
    lit_len: &HuffmanTable,
    dist_table: &HuffmanTable,
    out: &mut Vec<u8>,
) -> Result<(), AppError> {
    const LEN_BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    loop {
        let sym = lit_len.decode(reader)?;
        match sym {
            0..=255 => push_checked(out, sym as u8)?,
            256 => break,
            257..=285 => {
                let idx = usize::from(sym - 257);
                let length = LEN_BASE[idx] + reader.read_bits(LEN_EXTRA[idx])? as usize;
                let dist_sym = usize::from(dist_table.decode(reader)?);
                if dist_sym >= 30 {
                    return Err(AppError::InputPdf(
                        "invalid distance symbol in FlateDecode stream".to_string(),
                    ));
                }
                let distance =
                    DIST_BASE[dist_sym] + reader.read_bits(DIST_EXTRA[dist_sym])? as usize;
                if distance == 0 || distance > out.len() {
                    return Err(AppError::InputPdf(
                        "LZ77 back-reference distance out of bounds".to_string(),
                    ));
                }
                if out.len() + length > MAX_DECOMPRESSED_BYTES {
                    return Err(AppError::InputPdf(
                        "decompressed stream exceeds 256 MiB safety limit".to_string(),
                    ));
                }
                out.reserve(length);
                for _ in 0..length {
                    let b = out[out.len() - distance];
                    out.push(b);
                }
            }
            _ => {
                return Err(AppError::InputPdf(
                    "reserved literal/length symbol in FlateDecode".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Reverses PDF `/DecodeParms` PNG (`10..=15`) or TIFF (`2`) predictors.
pub fn apply_predictor(data: &[u8], params: PredictorParams) -> Result<Vec<u8>, AppError> {
    if params.predictor <= 1 {
        return Ok(data.to_vec());
    }

    let colors = params.colors.max(1);
    let bpc = params.bits_per_component.max(1);
    let cols = params.columns.max(1);
    let bytes_per_pixel = (colors * bpc).div_ceil(8).max(1);
    let row_bytes = (cols * colors * bpc).div_ceil(8);

    if params.predictor == 2 {
        // TIFF Predictor 2 (8-bit common case).
        if bpc != 8 || row_bytes == 0 {
            return Ok(data.to_vec());
        }
        let mut out = data.to_vec();
        for row in out.chunks_mut(row_bytes) {
            for i in bytes_per_pixel..row.len() {
                row[i] = row[i].wrapping_add(row[i - bytes_per_pixel]);
            }
        }
        return Ok(out);
    }

    if (10..=15).contains(&params.predictor) {
        let stride = row_bytes + 1;
        if stride <= 1 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(data.len());
        let mut prev_row = vec![0u8; row_bytes];

        for chunk in data.chunks(stride) {
            if chunk.is_empty() {
                break;
            }
            let filter_type = chunk[0];
            let raw = &chunk[1..];
            let mut cur_row = vec![0u8; raw.len()];
            for i in 0..raw.len() {
                let left = if i >= bytes_per_pixel {
                    cur_row[i - bytes_per_pixel]
                } else {
                    0
                };
                let up = prev_row.get(i).copied().unwrap_or(0);
                let up_left = if i >= bytes_per_pixel {
                    prev_row.get(i - bytes_per_pixel).copied().unwrap_or(0)
                } else {
                    0
                };
                cur_row[i] = match filter_type {
                    0 => raw[i],
                    1 => raw[i].wrapping_add(left),
                    2 => raw[i].wrapping_add(up),
                    3 => {
                        let avg = ((u16::from(left) + u16::from(up)) / 2) as u8;
                        raw[i].wrapping_add(avg)
                    }
                    4 => raw[i].wrapping_add(paeth_predictor(left, up, up_left)),
                    _ => {
                        return Err(AppError::InputPdf(format!(
                            "unsupported PNG predictor row filter byte {filter_type}"
                        )));
                    }
                };
            }
            out.extend_from_slice(&cur_row);
            prev_row.fill(0);
            prev_row[..cur_row.len()].copy_from_slice(&cur_row);
        }
        return Ok(out);
    }

    Err(AppError::InputPdf(format!(
        "unsupported PDF stream /Predictor {}",
        params.predictor
    )))
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ia = i32::from(a);
    let ib = i32::from(b);
    let ic = i32::from(c);
    let p = ia + ib - ic;
    let pa = (p - ia).abs();
    let pb = (p - ib).abs();
    let pc = (p - ic).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Decodes an `ASCIIHexDecode` PDF stream.
pub fn ascii_hex_decode(data: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    for &b in data {
        if b == b'>' {
            break;
        }
        if matches!(b, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
            continue;
        }
        let val = hex_nibble(b).ok_or_else(|| {
            AppError::InputPdf(format!("invalid byte {b:#04x} in ASCIIHexDecode stream"))
        })?;
        if let Some(hi) = high.take() {
            out.push((hi << 4) | val);
        } else {
            high = Some(val);
        }
    }
    if let Some(hi) = high {
        out.push(hi << 4);
    }
    Ok(out)
}

/// Decodes an `ASCII85Decode` PDF stream.
pub fn ascii85_decode(data: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::new();
    let mut group = [0u8; 5];
    let mut count = 0usize;
    let mut idx = 0usize;

    while idx < data.len() {
        let b = data[idx];
        idx += 1;
        if b == b'~' {
            break;
        }
        if matches!(b, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
            continue;
        }
        if b == b'z' && count == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(AppError::InputPdf(format!(
                "invalid byte {b:#04x} in ASCII85Decode stream"
            )));
        }
        group[count] = b - b'!';
        count += 1;
        if count == 5 {
            let mut acc: u64 = 0;
            for &d in &group {
                acc = acc * 85 + u64::from(d);
            }
            if acc > u64::from(u32::MAX) {
                return Err(AppError::InputPdf("ASCII85 group overflow".to_string()));
            }
            out.extend_from_slice(&(acc as u32).to_be_bytes());
            count = 0;
        }
    }

    if count == 1 {
        return Err(AppError::InputPdf(
            "truncated 1-byte final group in ASCII85Decode".to_string(),
        ));
    }
    if count > 1 {
        for slot in &mut group[count..5] {
            *slot = 84;
        }
        let mut acc: u64 = 0;
        for &d in &group {
            acc = acc * 85 + u64::from(d);
        }
        let bytes = (acc as u32).to_be_bytes();
        out.extend_from_slice(&bytes[..count - 1]);
    }
    Ok(out)
}

#[inline]
pub(crate) const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zlib_stored_roundtrip() {
        let payload = b"Hello PDF 1.5 Object Stream & Cross-Reference Stream!";
        let compressed = zlib_compress_stored(payload);
        let decompressed = flate_decompress(&compressed).expect("decompress stored");
        assert_eq!(decompressed, payload);
    }

    #[test]
    fn fixed_and_dynamic_deflate_vectors() {
        // Real RFC 1950 fixed-Huffman + LZ77 stream generated by standard zlib.
        let fixed_zlib: &[u8] = &[
            0x78, 0x9c, 0x73, 0xce, 0x48, 0x2c, 0x28, 0x49, 0x2d, 0x52, 0x30, 0xb4, 0x52, 0xf0,
            0xcc, 0x2b, 0x29, 0xca, 0x4f, 0x29, 0x4d, 0x2e, 0xc9, 0xcc, 0xcf, 0xe3, 0x72, 0x86,
            0x8a, 0x1b, 0x59, 0x29, 0x38, 0x16, 0x25, 0x67, 0x64, 0x96, 0xa4, 0x26, 0x97, 0x94,
            0x16, 0xa5, 0x72, 0x01, 0x00, 0x9c, 0xcf, 0x10, 0xdf,
        ];
        let out = flate_decompress(fixed_zlib).expect("decompress fixed huffman");
        assert_eq!(out, b"Chapter 1: Introduction\nChapter 2: Architecture\n");

        // Real RFC 1950 dynamic-Huffman + LZ77 stream (2,880 bytes -> 99 bytes at level 9).
        let dynamic_zlib: &[u8] = &[
            0x78, 0xda, 0xed, 0xcc, 0x41, 0x0a, 0x80, 0x20, 0x10, 0x46, 0xe1, 0xab, 0x4c, 0x07,
            0x28, 0x70, 0xdb, 0x22, 0x88, 0x20, 0x68, 0x27, 0x78, 0x82, 0xc1, 0x26, 0x14, 0x4a,
            0xc3, 0x46, 0xba, 0x7e, 0x75, 0x8e, 0xfe, 0xe5, 0xe3, 0xc1, 0x67, 0xb9, 0x28, 0x2d,
            0xd4, 0x0e, 0x34, 0x05, 0x3e, 0x55, 0x0a, 0x99, 0x2f, 0x9c, 0x78, 0x8d, 0x39, 0x91,
            0xe9, 0x4c, 0x4f, 0x2e, 0x6f, 0x7a, 0x73, 0x11, 0x1a, 0x8b, 0x0f, 0x51, 0xdf, 0x55,
            0xdf, 0x98, 0x6b, 0x5a, 0xf9, 0x90, 0xa4, 0xbc, 0x5f, 0x0d, 0x59, 0x38, 0x70, 0xe0,
            0xc0, 0x81, 0x03, 0x07, 0x0e, 0x1c, 0x38, 0x70, 0x7e, 0xe0, 0x3c, 0x18, 0xfa, 0xba,
            0xde,
        ];
        let expected_dyn =
            b"Part I -> Chapter 1 -> Section 1.1: Software Architecture Fundamentals! ".repeat(40);
        let out_dyn = flate_decompress(dynamic_zlib).expect("decompress dynamic huffman");
        assert_eq!(out_dyn, expected_dyn);
    }

    #[test]
    fn png_up_predictor_unfiltering() {
        // 2 rows of 3 bytes with PNG Up filter (filter byte = 2)
        let filtered = vec![2, 10, 20, 30, 2, 5, 5, 5];
        let params = PredictorParams {
            predictor: 12,
            colors: 1,
            bits_per_component: 8,
            columns: 3,
        };
        let raw = apply_predictor(&filtered, params).expect("png up");
        assert_eq!(raw, vec![10, 20, 30, 15, 25, 35]);
    }
}
