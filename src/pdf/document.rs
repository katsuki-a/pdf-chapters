//! High-level PDF document reader supporting:
//! - Traditional `xref` tables + incremental `/Prev` trailers
//! - PDF 1.5+ compressed `/XRef` cross-reference streams & hybrid `/XRefStm`
//! - PDF 1.5+ compressed `/ObjStm` object streams
//! - Resilient fallback object scanning when `startxref` offsets are misaligned
//! - Page tree traversal with cycle detection & ISO 32000-1 attribute inheritance
//! - Recursive outline (bookmark) extraction with indirect, direct, action, and named
//!   destination (`/Dests` dict & `/Names -> /Dests` Name Tree) resolution.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::error::AppError;
use crate::pdf::inflate::{
    apply_predictor, ascii85_decode, ascii_hex_decode, flate_decompress, PredictorParams,
};
use crate::pdf::lexer::{
    find_subslice, is_pdf_whitespace, parse_ascii_u16, parse_ascii_u32, rfind_subslice,
    LenResolverFn, PdfCursor,
};
use crate::pdf::object::{decode_pdf_text, ObjId, PdfDict, PdfObj};

/// Location of an indirect object in the source PDF file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XrefEntry {
    /// Deleted / free object slot.
    Free,
    /// Uncompressed `N G obj` starting at `offset` in the file buffer.
    Uncompressed { offset: usize, gen_num: u16 },
    /// Compressed inside `/Type /ObjStm` object `(stm_obj_num, 0)` at entry `index`.
    Compressed { stm_obj_num: u32, index: usize },
}

/// Inheritable page-tree attributes per ISO 32000-1 §7.7.3.4 Table 30.
#[derive(Debug, Clone, Default)]
pub struct InheritedPageAttrs {
    pub resources: Option<PdfObj>,
    pub media_box: Option<PdfObj>,
    pub crop_box: Option<PdfObj>,
    pub rotate: Option<PdfObj>,
}

/// Resolved `/Page` node in sequential 0-based document order.
#[derive(Debug, Clone)]
pub struct PageEntry {
    /// Original indirect object ID of this `/Page`.
    pub id: ObjId,
    /// Inherited attributes from ancestor `/Pages` nodes (if not overridden on the page itself).
    pub inherited: InheritedPageAttrs,
}

/// Single bookmark item discovered during recursive outline traversal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    /// Decoded human-readable bookmark title.
    pub title: String,
    /// Resolved 0-based target page number, or `None` if destination could not be resolved.
    pub page: Option<usize>,
    /// 0-indexed outline nesting depth (`0` = top-level item).
    pub depth: usize,
}

/// Document-level metadata extracted from the `/Info` dictionary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PdfMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
}

/// Loaded PDF document with lazy / cached object decompression.
pub struct PdfDocument {
    raw: Vec<u8>,
    xref: HashMap<u32, XrefEntry>,
    trailer: PdfDict,
    pages: Vec<PageEntry>,
    page_index_by_id: HashMap<u32, usize>,
    cache: RefCell<HashMap<u32, PdfObj>>,
    objstm_cache: RefCell<HashMap<u32, HashMap<u32, PdfObj>>>,
}

impl PdfDocument {
    /// Reads and parses a PDF file from disk.
    pub fn open(path: &Path) -> Result<Self, AppError> {
        let path_str = path.display().to_string();
        let bytes = fs::read(path).map_err(|e| AppError::input_io(&path_str, &e))?;
        Self::from_bytes(bytes)
    }

    /// Parses a PDF document from an in-memory byte buffer.
    pub fn from_bytes(raw: Vec<u8>) -> Result<Self, AppError> {
        let Some(header_pos) = find_subslice(&raw[..raw.len().min(1024)], b"%PDF-") else {
            return Err(AppError::InputPdf(
                "file does not begin with a valid '%PDF-' header".to_string(),
            ));
        };
        let _ = header_pos;

        let (mut xref, mut trailer) = match parse_xref_chain(&raw) {
            Ok((x, t)) if !x.is_empty() && t.contains_key(b"Root".as_slice()) => (x, t),
            _ => scan_fallback_xref(&raw)?,
        };

        // If `startxref` table missed any objects due to slightly shifted offsets, augment gently
        // only if `/Root` is invalid.
        if trailer.contains_key(b"Encrypt".as_slice()) {
            return Err(AppError::InputPdf(
                "encrypted PDF files are not supported; decrypt the PDF first (e.g. with qpdf --decrypt)"
                    .to_string(),
            ));
        }

        let mut doc = Self {
            raw,
            xref: std::mem::take(&mut xref),
            trailer: std::mem::take(&mut trailer),
            pages: Vec::new(),
            page_index_by_id: HashMap::new(),
            cache: RefCell::new(HashMap::new()),
            objstm_cache: RefCell::new(HashMap::new()),
        };

        // Verify `/Root` resolves; if offsets in `xref` were shifted (e.g., LF/CRLF corruption),
        // rebuild via fallback object scanner.
        if doc.root_dict().is_err() {
            let (fb_xref, fb_trailer) = scan_fallback_xref(&doc.raw)?;
            doc.xref = fb_xref;
            if fb_trailer.contains_key(b"Root".as_slice()) {
                doc.trailer = fb_trailer;
            }
            doc.cache.borrow_mut().clear();
        }

        doc.collect_pages()?;
        Ok(doc)
    }

    /// Returns the total number of pages in the document.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Returns the ordered slice of [`PageEntry`] records.
    #[must_use]
    pub fn pages(&self) -> &[PageEntry] {
        &self.pages
    }

    /// Returns the trailer dictionary.
    #[must_use]
    pub const fn trailer(&self) -> &PdfDict {
        &self.trailer
    }

    /// Extracts human-readable metadata from `/Info` if present.
    #[must_use]
    pub fn metadata(&self) -> PdfMetadata {
        let Some(info_obj) = self.trailer.get(b"Info".as_slice()) else {
            return PdfMetadata::default();
        };
        let Ok(resolved) = self.resolve(info_obj) else {
            return PdfMetadata::default();
        };
        let Some(dict) = resolved.as_dict() else {
            return PdfMetadata::default();
        };
        let read_str = |key: &[u8]| -> Option<String> {
            let obj = self.resolve(dict.get(key)?).ok()?;
            obj.as_str_bytes().map(decode_pdf_text)
        };
        PdfMetadata {
            title: read_str(b"Title"),
            author: read_str(b"Author"),
            subject: read_str(b"Subject"),
            keywords: read_str(b"Keywords"),
            creator: read_str(b"Creator"),
            producer: read_str(b"Producer"),
        }
    }

    /// Resolves an indirect reference `PdfObj::Ref` to its target [`PdfObj`], or clones a direct object.
    pub fn resolve(&self, obj: &PdfObj) -> Result<PdfObj, AppError> {
        match obj {
            PdfObj::Ref(id) => self.get_object(*id),
            other => Ok(other.clone()),
        }
    }

    /// Loads indirect object `id` (returning `PdfObj::Null` per ISO 32000-1 §7.3.10 if missing/free).
    pub fn get_object(&self, id: ObjId) -> Result<PdfObj, AppError> {
        let mut guard = HashSet::new();
        self.get_object_guarded(id, &mut guard)
    }

    fn get_object_guarded(&self, id: ObjId, active: &mut HashSet<u32>) -> Result<PdfObj, AppError> {
        if let Some(cached) = self.cache.borrow().get(&id.0) {
            return Ok(cached.clone());
        }
        if !active.insert(id.0) {
            return Err(AppError::InputPdf(format!(
                "cyclic object dependency detected while loading object {} {}",
                id.0, id.1
            )));
        }

        let result = match self.xref.get(&id.0).copied() {
            None | Some(XrefEntry::Free) => Ok(PdfObj::Null),
            Some(XrefEntry::Uncompressed { offset, .. }) => {
                if offset >= self.raw.len() {
                    return Err(AppError::InputPdf(format!(
                        "xref offset {offset} out of bounds for object {}",
                        id.0
                    )));
                }
                let mut cursor = PdfCursor::new(&self.raw, offset);
                let resolver = |len_id: ObjId| -> Result<Option<usize>, AppError> {
                    if active.contains(&len_id.0) {
                        return Ok(None);
                    }
                    let mut nested = active.clone();
                    let obj = self.get_object_guarded(len_id, &mut nested)?;
                    Ok(obj.as_usize())
                };
                let (_parsed_id, obj) = cursor.parse_indirect_object(&resolver)?;
                Ok(obj)
            }
            Some(XrefEntry::Compressed { stm_obj_num, index }) => {
                self.load_from_objstm(stm_obj_num, id.0, index, active)
            }
        };

        active.remove(&id.0);
        let obj = result?;
        self.cache.borrow_mut().insert(id.0, obj.clone());
        Ok(obj)
    }

    fn load_from_objstm(
        &self,
        stm_obj_num: u32,
        target_obj_num: u32,
        _index: usize,
        active: &mut HashSet<u32>,
    ) -> Result<PdfObj, AppError> {
        if let Some(stm_map) = self.objstm_cache.borrow().get(&stm_obj_num) {
            return Ok(stm_map
                .get(&target_obj_num)
                .cloned()
                .unwrap_or(PdfObj::Null));
        }

        let stm_obj = self.get_object_guarded((stm_obj_num, 0), active)?;
        let PdfObj::Stream { dict, data } = stm_obj else {
            return Err(AppError::InputPdf(format!(
                "object {stm_obj_num} referenced as /ObjStm is not a stream"
            )));
        };

        let decoded = self.decode_stream(&dict, &data)?;
        let n = dict
            .get(b"N".as_slice())
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_usize())
            .ok_or_else(|| AppError::InputPdf("missing /N in /ObjStm".to_string()))?;
        let first = dict
            .get(b"First".as_slice())
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_usize())
            .ok_or_else(|| AppError::InputPdf("missing /First in /ObjStm".to_string()))?;

        let mut header_cursor = PdfCursor::new(&decoded, 0);
        let mut pairs = Vec::with_capacity(n);
        for _ in 0..n {
            let num_tok = header_cursor.read_regular_token().ok_or_else(|| {
                AppError::InputPdf("truncated /ObjStm header object number".to_string())
            })?;
            let off_tok = header_cursor.read_regular_token().ok_or_else(|| {
                AppError::InputPdf("truncated /ObjStm header byte offset".to_string())
            })?;
            let obj_num = parse_ascii_u32(num_tok).ok_or_else(|| {
                AppError::InputPdf("invalid object number in /ObjStm header".to_string())
            })?;
            let rel_off = std::str::from_utf8(off_tok)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| {
                    AppError::InputPdf("invalid relative offset in /ObjStm header".to_string())
                })?;
            pairs.push((obj_num, rel_off));
        }

        let mut parsed_objects = HashMap::with_capacity(n);
        for (obj_num, rel_off) in pairs {
            let abs_off = first.saturating_add(rel_off);
            if abs_off < decoded.len() {
                let mut obj_cursor = PdfCursor::new(&decoded, abs_off);
                if let Ok(parsed) = obj_cursor.parse_direct_object() {
                    parsed_objects.insert(obj_num, parsed);
                }
            }
        }

        let found = parsed_objects
            .get(&target_obj_num)
            .cloned()
            .unwrap_or(PdfObj::Null);
        self.objstm_cache
            .borrow_mut()
            .insert(stm_obj_num, parsed_objects);
        Ok(found)
    }

    /// Decodes a PDF stream's payload according to its `/Filter` and `/DecodeParms`.
    pub fn decode_stream(&self, dict: &PdfDict, raw_data: &[u8]) -> Result<Vec<u8>, AppError> {
        decode_stream_with_dict(dict, raw_data, &|o| self.resolve(o))
    }

    pub(crate) fn root_dict(&self) -> Result<PdfDict, AppError> {
        let root_ref = self
            .trailer
            .get(b"Root".as_slice())
            .ok_or_else(|| AppError::InputPdf("PDF trailer missing /Root entry".to_string()))?;
        let root = self.resolve(root_ref)?;
        root.as_dict()
            .cloned()
            .ok_or_else(|| AppError::InputPdf("PDF /Root catalog is not a dictionary".to_string()))
    }

    fn collect_pages(&mut self) -> Result<(), AppError> {
        let root = self.root_dict()?;
        let pages_ref = root
            .get(b"Pages".as_slice())
            .ok_or_else(|| AppError::InputPdf("PDF catalog missing /Pages entry".to_string()))?;

        let mut visited = HashSet::new();
        let mut collected = Vec::new();
        self.walk_page_tree(
            pages_ref,
            &InheritedPageAttrs::default(),
            &mut visited,
            &mut collected,
        )?;

        self.page_index_by_id.clear();
        for (idx, entry) in collected.iter().enumerate() {
            self.page_index_by_id.insert(entry.id.0, idx);
        }
        self.pages = collected;
        Ok(())
    }

    fn walk_page_tree(
        &self,
        node_obj: &PdfObj,
        inherited: &InheritedPageAttrs,
        visited: &mut HashSet<u32>,
        out: &mut Vec<PageEntry>,
    ) -> Result<(), AppError> {
        let node_id = node_obj.as_ref();
        if let Some(id) = node_id {
            if !visited.insert(id.0) {
                return Err(AppError::InputPdf(format!(
                    "cycle detected in PDF /Pages tree at object {}",
                    id.0
                )));
            }
        }

        let resolved = self.resolve(node_obj)?;
        let dict = resolved.as_dict().ok_or_else(|| {
            AppError::InputPdf("invalid non-dictionary node in /Pages tree".to_string())
        })?;

        let mut next_inherited = inherited.clone();
        if let Some(res) = dict.get(b"Resources".as_slice()) {
            next_inherited.resources = Some(res.clone());
        }
        if let Some(mb) = dict.get(b"MediaBox".as_slice()) {
            next_inherited.media_box = Some(mb.clone());
        }
        if let Some(cb) = dict.get(b"CropBox".as_slice()) {
            next_inherited.crop_box = Some(cb.clone());
        }
        if let Some(rot) = dict.get(b"Rotate".as_slice()) {
            next_inherited.rotate = Some(rot.clone());
        }

        let node_type = dict
            .get(b"Type".as_slice())
            .and_then(|o| self.resolve(o).ok())
            .and_then(|o| o.as_name().map(ToOwned::to_owned));

        let has_kids = dict.contains_key(b"Kids".as_slice());
        if node_type.as_deref() == Some(b"Pages") || (node_type.is_none() && has_kids) {
            if let Some(kids_obj) = dict.get(b"Kids".as_slice()) {
                let kids_resolved = self.resolve(kids_obj)?;
                let kids = kids_resolved.as_array().ok_or_else(|| {
                    AppError::InputPdf("/Pages /Kids entry is not an array".to_string())
                })?;
                for kid in kids {
                    self.walk_page_tree(kid, &next_inherited, visited, out)?;
                }
            }
        } else {
            let id = node_id.ok_or_else(|| {
                AppError::InputPdf("direct /Page dictionary without indirect ObjId".to_string())
            })?;
            out.push(PageEntry {
                id,
                inherited: inherited.clone(),
            });
        }

        Ok(())
    }

    /// Extracts all outline (bookmark) items in document tree order with 0-based depths and page indices.
    pub fn outlines(&self) -> Result<Vec<OutlineItem>, AppError> {
        let root = self.root_dict()?;
        let Some(outlines_ref) = root.get(b"Outlines".as_slice()) else {
            return Ok(Vec::new());
        };
        let outlines_obj = self.resolve(outlines_ref)?;
        let Some(outlines_dict) = outlines_obj.as_dict() else {
            return Ok(Vec::new());
        };
        let Some(first_ref) = outlines_dict.get(b"First".as_slice()) else {
            return Ok(Vec::new());
        };

        let named_dests = self.collect_named_destinations(&root);
        let mut items = Vec::new();
        let mut visited = HashSet::new();
        self.walk_outline_siblings(first_ref, 0, &named_dests, &mut visited, &mut items)?;
        Ok(items)
    }

    fn walk_outline_siblings(
        &self,
        first_obj: &PdfObj,
        depth: usize,
        named_dests: &BTreeMap<Vec<u8>, PdfObj>,
        visited: &mut HashSet<u32>,
        out: &mut Vec<OutlineItem>,
    ) -> Result<(), AppError> {
        if depth > 64 {
            return Ok(());
        }
        let mut current_opt = Some(first_obj.clone());

        while let Some(cur) = current_opt {
            if let Some(id) = cur.as_ref() {
                if !visited.insert(id.0) {
                    // Break cleanly if a malformed PDF has a cyclic `/Next` or `/First` link.
                    break;
                }
            }

            let resolved = self.resolve(&cur)?;
            let Some(dict) = resolved.as_dict() else {
                break;
            };

            let title = dict
                .get(b"Title".as_slice())
                .and_then(|t| self.resolve(t).ok())
                .and_then(|t| t.as_str_bytes().map(decode_pdf_text))
                .unwrap_or_default();

            let page = self.resolve_outline_item_page(dict, named_dests);
            out.push(OutlineItem { title, page, depth });

            if let Some(child_first) = dict.get(b"First".as_slice()) {
                self.walk_outline_siblings(child_first, depth + 1, named_dests, visited, out)?;
            }

            current_opt = dict.get(b"Next".as_slice()).cloned();
        }

        Ok(())
    }

    fn resolve_outline_item_page(
        &self,
        item_dict: &PdfDict,
        named_dests: &BTreeMap<Vec<u8>, PdfObj>,
    ) -> Option<usize> {
        if let Some(dest) = item_dict.get(b"Dest".as_slice()) {
            return self.resolve_destination_page(dest, named_dests);
        }
        if let Some(action_ref) = item_dict.get(b"A".as_slice()) {
            let action = self.resolve(action_ref).ok()?;
            let action_dict = action.as_dict()?;
            let subtype = action_dict
                .get(b"S".as_slice())
                .and_then(|s| self.resolve(s).ok());
            if let Some(s) = subtype.as_ref().and_then(PdfObj::as_name) {
                if s != b"GoTo" {
                    return None;
                }
            }
            if let Some(d) = action_dict.get(b"D".as_slice()) {
                return self.resolve_destination_page(d, named_dests);
            }
        }
        None
    }

    fn resolve_destination_page(
        &self,
        dest_obj: &PdfObj,
        named_dests: &BTreeMap<Vec<u8>, PdfObj>,
    ) -> Option<usize> {
        let resolved = self.resolve(dest_obj).ok()?;
        match &resolved {
            PdfObj::Array(arr) => self.page_from_dest_array(arr),
            PdfObj::Dict(d) => {
                let inner = d.get(b"D".as_slice())?;
                let inner_res = self.resolve(inner).ok()?;
                self.page_from_dest_array(inner_res.as_array()?)
            }
            PdfObj::Name(name) => {
                let target = named_dests.get(name)?;
                self.resolve_named_target(target)
            }
            PdfObj::Str(name_bytes) => {
                let target = named_dests.get(name_bytes)?;
                self.resolve_named_target(target)
            }
            _ => None,
        }
    }

    fn resolve_named_target(&self, target: &PdfObj) -> Option<usize> {
        let resolved = self.resolve(target).ok()?;
        match &resolved {
            PdfObj::Array(arr) => self.page_from_dest_array(arr),
            PdfObj::Dict(d) => {
                let inner = self.resolve(d.get(b"D".as_slice())?).ok()?;
                self.page_from_dest_array(inner.as_array()?)
            }
            _ => None,
        }
    }

    fn page_from_dest_array(&self, arr: &[PdfObj]) -> Option<usize> {
        let first = arr.first()?;
        match first {
            PdfObj::Ref(id) => self.page_index_by_id.get(&id.0).copied(),
            PdfObj::Int(idx) => {
                let page_idx = usize::try_from(*idx).ok()?;
                (page_idx < self.pages.len()).then_some(page_idx)
            }
            _ => None,
        }
    }

    fn collect_named_destinations(&self, root: &PdfDict) -> BTreeMap<Vec<u8>, PdfObj> {
        let mut map = BTreeMap::new();

        // PDF 1.1 `/Root -> /Dests` dictionary
        if let Some(dests_ref) = root.get(b"Dests".as_slice()) {
            if let Ok(dests_obj) = self.resolve(dests_ref) {
                if let Some(dict) = dests_obj.as_dict() {
                    for (k, v) in dict {
                        map.insert(k.clone(), v.clone());
                    }
                }
            }
        }

        // PDF 1.2+ `/Root -> /Names -> /Dests` Name Tree
        if let Some(names_ref) = root.get(b"Names".as_slice()) {
            if let Ok(names_obj) = self.resolve(names_ref) {
                if let Some(names_dict) = names_obj.as_dict() {
                    if let Some(dests_tree_ref) = names_dict.get(b"Dests".as_slice()) {
                        let mut visited = HashSet::new();
                        self.walk_name_tree(dests_tree_ref, &mut visited, &mut map);
                    }
                }
            }
        }

        map
    }

    fn walk_name_tree(
        &self,
        node_ref: &PdfObj,
        visited: &mut HashSet<u32>,
        out: &mut BTreeMap<Vec<u8>, PdfObj>,
    ) {
        if let Some(id) = node_ref.as_ref() {
            if !visited.insert(id.0) {
                return;
            }
        }
        let Ok(node) = self.resolve(node_ref) else {
            return;
        };
        let Some(dict) = node.as_dict() else {
            return;
        };

        if let Some(names_obj) = dict.get(b"Names".as_slice()) {
            if let Ok(resolved) = self.resolve(names_obj) {
                if let Some(arr) = resolved.as_array() {
                    for pair in arr.chunks_exact(2) {
                        let key_opt = self.resolve(&pair[0]).ok().and_then(|k| match k {
                            PdfObj::Str(b) | PdfObj::Name(b) => Some(b),
                            _ => None,
                        });
                        if let Some(key) = key_opt {
                            out.insert(key, pair[1].clone());
                        }
                    }
                }
            }
        }

        if let Some(kids_obj) = dict.get(b"Kids".as_slice()) {
            if let Ok(resolved) = self.resolve(kids_obj) {
                if let Some(kids) = resolved.as_array() {
                    for kid in kids {
                        self.walk_name_tree(kid, visited, out);
                    }
                }
            }
        }
    }

    /// Look up 0-based page index for a `/Page` object number.
    #[must_use]
    pub fn page_index_of_obj(&self, obj_num: u32) -> Option<usize> {
        self.page_index_by_id.get(&obj_num).copied()
    }
}

fn decode_stream_with_dict<F>(
    dict: &PdfDict,
    raw_data: &[u8],
    resolve: &F,
) -> Result<Vec<u8>, AppError>
where
    F: Fn(&PdfObj) -> Result<PdfObj, AppError>,
{
    let mut filters: Vec<Vec<u8>> = Vec::new();
    if let Some(filter_entry) = dict.get(b"Filter".as_slice()) {
        let resolved = resolve(filter_entry)?;
        match resolved {
            PdfObj::Name(n) => filters.push(n),
            PdfObj::Array(arr) => {
                for item in arr {
                    if let Some(n) = resolve(&item)?.as_name() {
                        filters.push(n.to_vec());
                    }
                }
            }
            _ => {}
        }
    }

    let mut parms_list: Vec<Option<PdfDict>> = Vec::new();
    if let Some(dp_entry) = dict.get(b"DecodeParms".as_slice()) {
        let resolved = resolve(dp_entry)?;
        match resolved {
            PdfObj::Dict(d) => parms_list.push(Some(d)),
            PdfObj::Array(arr) => {
                for item in arr {
                    parms_list.push(resolve(&item)?.as_dict().cloned());
                }
            }
            _ => {}
        }
    }

    let mut buf = raw_data.to_vec();
    for (idx, filter) in filters.iter().enumerate() {
        let parms = parms_list.get(idx).and_then(Clone::clone);
        match filter.as_slice() {
            b"FlateDecode" | b"Fl" => {
                buf = flate_decompress(&buf)?;
                if let Some(p_dict) = parms {
                    let pred = extract_predictor_params(&p_dict, resolve);
                    if pred.predictor > 1 {
                        buf = apply_predictor(&buf, pred)?;
                    }
                }
            }
            b"ASCIIHexDecode" | b"AHx" => {
                buf = ascii_hex_decode(&buf)?;
            }
            b"ASCII85Decode" | b"A85" => {
                buf = ascii85_decode(&buf)?;
            }
            other => {
                return Err(AppError::InputPdf(format!(
                    "unsupported PDF stream filter '/{}'",
                    String::from_utf8_lossy(other)
                )));
            }
        }
    }

    Ok(buf)
}

fn extract_predictor_params<F>(dict: &PdfDict, resolve: &F) -> PredictorParams
where
    F: Fn(&PdfObj) -> Result<PdfObj, AppError>,
{
    let get_int = |k: &[u8]| -> Option<i64> { dict.get(k).and_then(|v| resolve(v).ok())?.as_int() };
    PredictorParams {
        predictor: get_int(b"Predictor").unwrap_or(1),
        colors: get_int(b"Colors")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(1),
        bits_per_component: get_int(b"BitsPerComponent")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(8),
        columns: get_int(b"Columns")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(1),
    }
}

fn parse_xref_chain(raw: &[u8]) -> Result<(HashMap<u32, XrefEntry>, PdfDict), AppError> {
    let tail_start = raw.len().saturating_sub(4096);
    let rel = rfind_subslice(&raw[tail_start..], b"startxref")
        .ok_or_else(|| AppError::InputPdf("PDF missing 'startxref' footer".to_string()))?;
    let mut cursor = PdfCursor::new(raw, tail_start + rel + b"startxref".len());
    let off_tok = cursor
        .read_regular_token()
        .ok_or_else(|| AppError::InputPdf("missing byte offset after 'startxref'".to_string()))?;
    let initial_offset = std::str::from_utf8(off_tok)
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| AppError::InputPdf("invalid integer after 'startxref'".to_string()))?;

    let mut combined_xref: HashMap<u32, XrefEntry> = HashMap::new();
    let mut newest_trailer: Option<PdfDict> = None;
    let mut visited_offsets: HashSet<usize> = HashSet::new();
    let mut queue = vec![initial_offset];

    while let Some(xref_offset) = queue.pop() {
        if xref_offset >= raw.len() || !visited_offsets.insert(xref_offset) {
            continue;
        }

        let (section_xref, section_trailer) = parse_single_xref_at(raw, xref_offset)?;
        for (obj_num, entry) in section_xref {
            // Older `/Prev` revisions must NOT overwrite newer revisions already recorded.
            combined_xref.entry(obj_num).or_insert(entry);
        }

        // Hybrid-reference PDFs: `/XRefStm` in a revision's trailer holds supplemental entries
        // for that same revision (takes priority over `/Prev`, subordinate to primary newest).
        if let Some(xref_stm_off) = section_trailer
            .get(b"XRefStm".as_slice())
            .and_then(PdfObj::as_usize)
        {
            if let Some(prev_off) = section_trailer
                .get(b"Prev".as_slice())
                .and_then(PdfObj::as_usize)
            {
                // Push `prev_off` first so LIFO pops `xref_stm_off` before older `prev_off`!
                queue.push(prev_off);
            }
            queue.push(xref_stm_off);
        } else if let Some(prev_off) = section_trailer
            .get(b"Prev".as_slice())
            .and_then(PdfObj::as_usize)
        {
            queue.push(prev_off);
        }

        if let Some(existing) = &mut newest_trailer {
            for (k, v) in section_trailer {
                existing.entry(k).or_insert(v);
            }
        } else {
            newest_trailer = Some(section_trailer);
        }
    }

    let trailer = newest_trailer
        .ok_or_else(|| AppError::InputPdf("failed to parse PDF trailer".to_string()))?;
    Ok((combined_xref, trailer))
}

fn parse_single_xref_at(
    raw: &[u8],
    offset: usize,
) -> Result<(HashMap<u32, XrefEntry>, PdfDict), AppError> {
    let mut cursor = PdfCursor::new(raw, offset);
    cursor.skip_ws_and_comments();

    if raw[cursor.pos..].starts_with(b"xref")
        && raw
            .get(cursor.pos + 4)
            .is_some_and(|&b| is_pdf_whitespace(b))
    {
        cursor.pos += 4;
        return parse_traditional_xref(&mut cursor);
    }

    // PDF 1.5+ Cross-Reference Stream (`N G obj << /Type /XRef ... >> stream ... endstream`)
    parse_xref_stream(raw, offset)
}

fn parse_traditional_xref(
    cursor: &mut PdfCursor<'_>,
) -> Result<(HashMap<u32, XrefEntry>, PdfDict), AppError> {
    let mut entries = HashMap::new();
    let raw = cursor.buffer();

    loop {
        cursor.skip_ws_and_comments();
        if raw[cursor.pos..].starts_with(b"trailer") {
            cursor.pos += b"trailer".len();
            break;
        }
        let first_tok = cursor.read_regular_token().ok_or_else(|| {
            AppError::InputPdf("unexpected EOF inside traditional xref table".to_string())
        })?;
        if first_tok == b"trailer" {
            break;
        }
        let count_tok = cursor.read_regular_token().ok_or_else(|| {
            AppError::InputPdf("missing subsection count in xref table".to_string())
        })?;
        let start_obj = parse_ascii_u32(first_tok).ok_or_else(|| {
            AppError::InputPdf("invalid subsection start object in xref table".to_string())
        })?;
        let count = parse_ascii_u32(count_tok).ok_or_else(|| {
            AppError::InputPdf("invalid subsection count in xref table".to_string())
        })?;

        for i in 0..count {
            let off_tok = cursor
                .read_regular_token()
                .ok_or_else(|| AppError::InputPdf("truncated xref entry offset".to_string()))?;
            let gen_tok = cursor
                .read_regular_token()
                .ok_or_else(|| AppError::InputPdf("truncated xref entry generation".to_string()))?;
            let flag_tok = cursor
                .read_regular_token()
                .ok_or_else(|| AppError::InputPdf("truncated xref entry flag".to_string()))?;

            let obj_num = start_obj + i;
            if flag_tok == b"n" {
                let off = std::str::from_utf8(off_tok)
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let gen_num = parse_ascii_u16(gen_tok).unwrap_or(0);
                if off > 0 {
                    entries.entry(obj_num).or_insert(XrefEntry::Uncompressed {
                        offset: off,
                        gen_num,
                    });
                }
            } else {
                entries.entry(obj_num).or_insert(XrefEntry::Free);
            }
        }
    }

    cursor.skip_ws_and_comments();
    if raw.get(cursor.pos..cursor.pos + 2) != Some(b"<<") {
        return Err(AppError::InputPdf(
            "expected '<<' dictionary after 'trailer'".to_string(),
        ));
    }
    let none_resolver: Option<&LenResolverFn> = None;
    let trailer = cursor.parse_dict(0, none_resolver)?;
    Ok((entries, trailer))
}

fn parse_xref_stream(
    raw: &[u8],
    offset: usize,
) -> Result<(HashMap<u32, XrefEntry>, PdfDict), AppError> {
    let mut cursor = PdfCursor::new(raw, offset);
    let no_indirect_len = |_id: ObjId| -> Result<Option<usize>, AppError> { Ok(None) };
    let (_id, obj) = cursor.parse_indirect_object(&no_indirect_len)?;
    let PdfObj::Stream { dict, data } = obj else {
        return Err(AppError::InputPdf(
            "startxref points neither to 'xref' keyword nor to an /XRef stream".to_string(),
        ));
    };

    let decoded = decode_stream_with_dict(&dict, &data, &|o| Ok(o.clone()))?;

    let w_arr = dict
        .get(b"W".as_slice())
        .and_then(PdfObj::as_array)
        .ok_or_else(|| AppError::InputPdf("/XRef stream missing /W array".to_string()))?;
    if w_arr.len() != 3 {
        return Err(AppError::InputPdf(
            "/XRef stream /W array must have 3 elements".to_string(),
        ));
    }
    let w0 = w_arr[0].as_usize().unwrap_or(0);
    let w1 = w_arr[1].as_usize().unwrap_or(0);
    let w2 = w_arr[2].as_usize().unwrap_or(0);
    let entry_width = w0 + w1 + w2;
    if entry_width == 0 {
        return Err(AppError::InputPdf(
            "/XRef stream has zero entry width".to_string(),
        ));
    }

    let size = dict
        .get(b"Size".as_slice())
        .and_then(PdfObj::as_usize)
        .unwrap_or(0);
    let subsections: Vec<(u32, u32)> =
        if let Some(idx_arr) = dict.get(b"Index".as_slice()).and_then(PdfObj::as_array) {
            idx_arr
                .chunks_exact(2)
                .filter_map(|pair| {
                    let first = u32::try_from(pair[0].as_int()?).ok()?;
                    let count = u32::try_from(pair[1].as_int()?).ok()?;
                    Some((first, count))
                })
                .collect()
        } else {
            vec![(0, u32::try_from(size).unwrap_or(0))]
        };

    let mut entries = HashMap::new();
    let mut byte_pos = 0usize;
    for (first_obj, count) in subsections {
        for i in 0..count {
            if byte_pos + entry_width > decoded.len() {
                break;
            }
            let f_type = if w0 == 0 {
                1
            } else {
                read_be_uint(&decoded[byte_pos..byte_pos + w0])
            };
            let field2 = read_be_uint(&decoded[byte_pos + w0..byte_pos + w0 + w1]);
            let field3 = read_be_uint(&decoded[byte_pos + w0 + w1..byte_pos + entry_width]);
            byte_pos += entry_width;

            let obj_num = first_obj + i;
            let entry = match f_type {
                0 => XrefEntry::Free,
                1 => XrefEntry::Uncompressed {
                    offset: usize::try_from(field2).unwrap_or(0),
                    gen_num: u16::try_from(field3).unwrap_or(0),
                },
                2 => XrefEntry::Compressed {
                    stm_obj_num: u32::try_from(field2).unwrap_or(0),
                    index: usize::try_from(field3).unwrap_or(0),
                },
                _ => continue,
            };
            entries.entry(obj_num).or_insert(entry);
        }
    }

    Ok((entries, dict))
}

fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut acc = 0u64;
    for &b in bytes {
        acc = (acc << 8) | u64::from(b);
    }
    acc
}

/// Fallback linear scanner that locates `N G obj` headers and `trailer << ... >>` when
/// `startxref` byte offsets are inaccurate.
fn scan_fallback_xref(raw: &[u8]) -> Result<(HashMap<u32, XrefEntry>, PdfDict), AppError> {
    let mut entries = HashMap::new();
    let mut trailer = BTreeMap::new();
    let mut i = 0usize;

    while i < raw.len() {
        // Skip leading whitespace
        while i < raw.len() && is_pdf_whitespace(raw[i]) {
            i += 1;
        }
        if i >= raw.len() {
            break;
        }

        if raw[i..].starts_with(b"trailer")
            && raw
                .get(i + 7)
                .is_some_and(|&b| is_pdf_whitespace(b) || b == b'<')
        {
            let mut cursor = PdfCursor::new(raw, i + 7);
            cursor.skip_ws_and_comments();
            if raw.get(cursor.pos..cursor.pos + 2) == Some(b"<<") {
                let none_res: Option<&LenResolverFn> = None;
                if let Ok(dict) = cursor.parse_dict(0, none_res) {
                    for (k, v) in dict {
                        trailer.insert(k, v);
                    }
                    i = cursor.pos;
                    continue;
                }
            }
        }

        if raw[i].is_ascii_digit() {
            let start = i;
            let mut cursor = PdfCursor::new(raw, start);
            if let (Some(t1), Some(t2), Some(t3)) = (
                cursor.read_regular_token(),
                cursor.read_regular_token(),
                cursor.read_regular_token(),
            ) {
                if t3 == b"obj" {
                    if let (Some(obj_num), Some(gen_num)) =
                        (parse_ascii_u32(t1), parse_ascii_u16(t2))
                    {
                        entries.insert(
                            obj_num,
                            XrefEntry::Uncompressed {
                                offset: start,
                                gen_num,
                            },
                        );
                        // Also check if this object is an `/XRef` stream carrying `/Root`.
                        let no_len = |_id: ObjId| -> Result<Option<usize>, AppError> { Ok(None) };
                        let mut obj_cur = PdfCursor::new(raw, start);
                        if let Ok((_id, PdfObj::Stream { dict, .. })) =
                            obj_cur.parse_indirect_object(&no_len)
                        {
                            if dict.get(b"Type".as_slice()).and_then(PdfObj::as_name)
                                == Some(b"XRef")
                            {
                                for (k, v) in dict {
                                    trailer.insert(k, v);
                                }
                            }
                        }
                        i = cursor.pos;
                        continue;
                    }
                }
            }
        }

        // Advance to next line
        while i < raw.len() && raw[i] != b'\n' && raw[i] != b'\r' {
            i += 1;
        }
        while i < raw.len() && (raw[i] == b'\n' || raw[i] == b'\r') {
            i += 1;
        }
    }

    if entries.is_empty() {
        return Err(AppError::InputPdf(
            "no valid PDF objects found in input file".to_string(),
        ));
    }
    Ok((entries, trailer))
}
