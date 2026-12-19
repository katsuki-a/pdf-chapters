//! Sub-document page-slice extraction, reachability garbage collection,
//! PDF object serialization, and atomic file writing.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::AppError;
use crate::pdf::document::PdfDocument;
use crate::pdf::object::{encode_pdf_text, ObjId, PdfDict, PdfObj};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Options controlling how a split PDF section is serialized.
#[derive(Debug, Clone)]
pub struct WriteOptions {
    /// Copy `/Info` metadata from the source PDF when available.
    pub preserve_metadata: bool,
    /// Override `/Info` `/Title` with this section title when `preserve_metadata` is enabled.
    pub section_title: Option<String>,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            preserve_metadata: true,
            section_title: None,
        }
    }
}

/// Extracts pages `[start_page, end_page)` (0-based, half-open) from `doc` and atomically writes
/// a standalone PDF file to `output_path`.
pub fn write_page_range_atomic(
    doc: &PdfDocument,
    start_page: usize,
    end_page: usize,
    output_path: &Path,
    options: &WriteOptions,
) -> Result<(), AppError> {
    let pdf_bytes = extract_page_range_bytes(doc, start_page, end_page, options)?;
    atomic_write_bytes(output_path, &pdf_bytes)
}

/// Extracts pages `[start_page, end_page)` from `doc` into an in-memory PDF byte buffer.
pub fn extract_page_range_bytes(
    doc: &PdfDocument,
    start_page: usize,
    end_page: usize,
    options: &WriteOptions,
) -> Result<Vec<u8>, AppError> {
    let total = doc.page_count();
    if start_page >= end_page || end_page > total {
        return Err(AppError::InputPdf(format!(
            "invalid page range [{start_page}, {end_page}) for PDF with {total} pages"
        )));
    }

    let selected_slice = &doc.pages()[start_page..end_page];
    let selected_page_nums: HashSet<u32> = selected_slice.iter().map(|p| p.id.0).collect();
    let all_page_nums: HashSet<u32> = doc.pages().iter().map(|p| p.id.0).collect();

    // Reserve fixed synthetic IDs at the top of the new document:
    // 1 0 obj -> /Catalog
    // 2 0 obj -> /Pages root
    // 3..(3 + k) -> extracted /Page objects in order
    let catalog_new_id: u32 = 1;
    let pages_root_new_id: u32 = 2;
    let mut next_new_id: u32 = 3;

    let mut id_map: HashMap<u32, u32> = HashMap::new();
    for entry in selected_slice {
        id_map.insert(entry.id.0, next_new_id);
        next_new_id += 1;
    }

    // Prepare materialized `/Page` dictionaries and discover reachable dependency objects.
    let mut queue: VecDeque<u32> = VecDeque::new();
    let mut new_objects: BTreeMap<u32, PdfObj> = BTreeMap::new();

    for entry in selected_slice {
        let orig_obj = doc.get_object(entry.id)?;
        let mut page_dict = orig_obj.as_dict().cloned().ok_or_else(|| {
            AppError::InputPdf(format!("page object {} is not a dictionary", entry.id.0))
        })?;

        // Materialize inherited attributes if missing on the leaf `/Page`.
        if !page_dict.contains_key(b"Resources".as_slice()) {
            if let Some(res) = &entry.inherited.resources {
                page_dict.insert(b"Resources".to_vec(), res.clone());
            } else {
                page_dict.insert(b"Resources".to_vec(), PdfObj::Dict(BTreeMap::new()));
            }
        }
        if !page_dict.contains_key(b"MediaBox".as_slice()) {
            if let Some(mb) = &entry.inherited.media_box {
                page_dict.insert(b"MediaBox".to_vec(), mb.clone());
            }
        }
        if !page_dict.contains_key(b"CropBox".as_slice()) {
            if let Some(cb) = &entry.inherited.crop_box {
                page_dict.insert(b"CropBox".to_vec(), cb.clone());
            }
        }
        if !page_dict.contains_key(b"Rotate".as_slice()) {
            if let Some(rot) = &entry.inherited.rotate {
                page_dict.insert(b"Rotate".to_vec(), rot.clone());
            }
        }

        // Re-parent to our clean `/Pages` root after rewriting source references, and strip
        // structure-tree back-pointers that could pull in the entire document's `/StructTreeRoot`.
        page_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Page".to_vec()));
        page_dict.remove(b"Parent".as_slice());
        page_dict.remove(b"StructParents".as_slice());

        // Sanitize `/Annots` so cross-chapter internal `/Link` annotations pointing to
        // excluded pages do not dangle or drag excluded pages into the split output.
        if let Some(annots_entry) = page_dict.get(b"Annots".as_slice()).cloned() {
            let cleaned_annots =
                sanitize_page_annots(doc, &annots_entry, &selected_page_nums, &all_page_nums)?;
            if cleaned_annots.is_empty() {
                page_dict.remove(b"Annots".as_slice());
            } else {
                page_dict.insert(b"Annots".to_vec(), PdfObj::Array(cleaned_annots));
            }
        }

        // Collect all indirect references inside `page_dict`.
        for v in page_dict.values() {
            enqueue_refs(
                v,
                &selected_page_nums,
                &all_page_nums,
                &mut id_map,
                &mut next_new_id,
                &mut queue,
            );
        }

        let mapped_page_id = id_map[&entry.id.0];
        let PdfObj::Dict(mut rewritten_dict) = rewrite_refs(&PdfObj::Dict(page_dict), &id_map)
        else {
            unreachable!()
        };
        rewritten_dict.insert(b"Parent".to_vec(), PdfObj::Ref((pages_root_new_id, 0)));
        new_objects.insert(mapped_page_id, PdfObj::Dict(rewritten_dict));
    }

    // BFS over all reachable indirect objects (fonts, content streams, images, color spaces, etc.).
    while let Some(old_num) = queue.pop_front() {
        let new_num = id_map[&old_num];
        if new_objects.contains_key(&new_num) {
            continue;
        }
        let mut obj = doc.get_object((old_num, 0))?;

        // Never pull an old `/Pages` intermediate tree node into the output.
        if let Some(d) = obj.as_dict() {
            if d.get(b"Type".as_slice()).and_then(PdfObj::as_name) == Some(b"Pages") {
                new_objects.insert(new_num, PdfObj::Null);
                continue;
            }
        }

        // Prune any nested keys pointing to excluded `/Page` objects (e.g. inside indirect `/Link` annot).
        obj = prune_excluded_page_refs(obj, &selected_page_nums, &all_page_nums);

        enqueue_refs(
            &obj,
            &selected_page_nums,
            &all_page_nums,
            &mut id_map,
            &mut next_new_id,
            &mut queue,
        );
        let rewritten = rewrite_refs(&obj, &id_map);
        new_objects.insert(new_num, rewritten);
    }

    // Rewrite `/Page` dictionaries once more now that `id_map` is complete.
    // (Wait: `enqueue_refs` already assigned `id_map` IDs before `rewrite_refs` ran on each object!)

    // Build `/Pages` root (`2 0 obj`).
    let kids: Vec<PdfObj> = selected_slice
        .iter()
        .map(|p| PdfObj::Ref((id_map[&p.id.0], 0)))
        .collect();
    let mut pages_dict: PdfDict = BTreeMap::new();
    pages_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Pages".to_vec()));
    pages_dict.insert(
        b"Count".to_vec(),
        PdfObj::Int(i64::try_from(kids.len()).unwrap_or(0)),
    );
    pages_dict.insert(b"Kids".to_vec(), PdfObj::Array(kids));
    new_objects.insert(pages_root_new_id, PdfObj::Dict(pages_dict));

    // Build `/Catalog` (`1 0 obj`).
    let mut catalog_dict: PdfDict = BTreeMap::new();
    catalog_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Catalog".to_vec()));
    catalog_dict.insert(b"Pages".to_vec(), PdfObj::Ref((pages_root_new_id, 0)));
    new_objects.insert(catalog_new_id, PdfObj::Dict(catalog_dict));

    // Optionally attach `/Info` metadata dictionary.
    let mut info_new_id: Option<u32> = None;
    if options.preserve_metadata {
        if let Some(info_dict) = build_info_dict(doc, options.section_title.as_deref()) {
            let id = next_new_id;
            next_new_id += 1;
            new_objects.insert(id, PdfObj::Dict(info_dict));
            info_new_id = Some(id);
        }
    }

    Ok(serialize_pdf_document(
        &new_objects,
        next_new_id,
        catalog_new_id,
        info_new_id,
    ))
}

fn sanitize_page_annots(
    doc: &PdfDocument,
    annots_entry: &PdfObj,
    selected_page_nums: &HashSet<u32>,
    all_page_nums: &HashSet<u32>,
) -> Result<Vec<PdfObj>, AppError> {
    let resolved = doc.resolve(annots_entry)?;
    let Some(arr) = resolved.as_array() else {
        return Ok(Vec::new());
    };

    let mut kept = Vec::new();
    for item in arr {
        let Ok(annot_obj) = doc.resolve(item) else {
            continue;
        };
        let Some(annot_dict) = annot_obj.as_dict() else {
            continue;
        };
        if annot_targets_excluded_page(doc, annot_dict, selected_page_nums, all_page_nums) {
            continue;
        }
        // Inline the clean annotation dict (removing `/P` parent page pointer if it points elsewhere)
        let mut clean = annot_dict.clone();
        if let Some(PdfObj::Ref(pid)) = clean.get(b"P".as_slice()) {
            if !selected_page_nums.contains(&pid.0) {
                clean.remove(b"P".as_slice());
            }
        }
        kept.push(PdfObj::Dict(clean));
    }
    Ok(kept)
}

fn annot_targets_excluded_page(
    doc: &PdfDocument,
    annot_dict: &PdfDict,
    selected_page_nums: &HashSet<u32>,
    all_page_nums: &HashSet<u32>,
) -> bool {
    if let Some(dest) = annot_dict.get(b"Dest".as_slice()) {
        if obj_mentions_excluded_page(doc, dest, selected_page_nums, all_page_nums) {
            return true;
        }
    }
    if let Some(action) = annot_dict.get(b"A".as_slice()) {
        if obj_mentions_excluded_page(doc, action, selected_page_nums, all_page_nums) {
            return true;
        }
    }
    false
}

fn obj_mentions_excluded_page(
    doc: &PdfDocument,
    obj: &PdfObj,
    selected_page_nums: &HashSet<u32>,
    all_page_nums: &HashSet<u32>,
) -> bool {
    match obj {
        PdfObj::Ref(id) => {
            if all_page_nums.contains(&id.0) && !selected_page_nums.contains(&id.0) {
                return true;
            }
            if let Ok(resolved) = doc.get_object(*id) {
                return obj_mentions_excluded_page_direct(
                    &resolved,
                    selected_page_nums,
                    all_page_nums,
                );
            }
            false
        }
        other => obj_mentions_excluded_page_direct(other, selected_page_nums, all_page_nums),
    }
}

fn obj_mentions_excluded_page_direct(
    obj: &PdfObj,
    selected_page_nums: &HashSet<u32>,
    all_page_nums: &HashSet<u32>,
) -> bool {
    match obj {
        PdfObj::Ref(id) => all_page_nums.contains(&id.0) && !selected_page_nums.contains(&id.0),
        PdfObj::Array(arr) => arr
            .iter()
            .any(|v| obj_mentions_excluded_page_direct(v, selected_page_nums, all_page_nums)),
        PdfObj::Dict(d) => d
            .values()
            .any(|v| obj_mentions_excluded_page_direct(v, selected_page_nums, all_page_nums)),
        _ => false,
    }
}

fn prune_excluded_page_refs(
    obj: PdfObj,
    selected_page_nums: &HashSet<u32>,
    all_page_nums: &HashSet<u32>,
) -> PdfObj {
    match obj {
        PdfObj::Ref(id) if all_page_nums.contains(&id.0) && !selected_page_nums.contains(&id.0) => {
            PdfObj::Null
        }
        PdfObj::Array(arr) => PdfObj::Array(
            arr.into_iter()
                .map(|v| prune_excluded_page_refs(v, selected_page_nums, all_page_nums))
                .collect(),
        ),
        PdfObj::Dict(dict) => {
            let mut out = BTreeMap::new();
            for (k, v) in dict {
                let mapped = prune_excluded_page_refs(v, selected_page_nums, all_page_nums);
                if mapped != PdfObj::Null {
                    out.insert(k, mapped);
                }
            }
            PdfObj::Dict(out)
        }
        PdfObj::Stream { dict, data } => {
            let PdfObj::Dict(clean_dict) =
                prune_excluded_page_refs(PdfObj::Dict(dict), selected_page_nums, all_page_nums)
            else {
                unreachable!()
            };
            PdfObj::Stream {
                dict: clean_dict,
                data,
            }
        }
        other => other,
    }
}

fn enqueue_refs(
    obj: &PdfObj,
    selected_page_nums: &HashSet<u32>,
    all_page_nums: &HashSet<u32>,
    id_map: &mut HashMap<u32, u32>,
    next_new_id: &mut u32,
    queue: &mut VecDeque<u32>,
) {
    match obj {
        PdfObj::Ref((num, _gen)) => {
            if all_page_nums.contains(num) && !selected_page_nums.contains(num) {
                return;
            }
            if !id_map.contains_key(num) {
                let assigned = *next_new_id;
                *next_new_id += 1;
                id_map.insert(*num, assigned);
                queue.push_back(*num);
            }
        }
        PdfObj::Array(arr) => {
            for item in arr {
                enqueue_refs(
                    item,
                    selected_page_nums,
                    all_page_nums,
                    id_map,
                    next_new_id,
                    queue,
                );
            }
        }
        PdfObj::Dict(dict) => {
            for val in dict.values() {
                enqueue_refs(
                    val,
                    selected_page_nums,
                    all_page_nums,
                    id_map,
                    next_new_id,
                    queue,
                );
            }
        }
        PdfObj::Stream { dict, .. } => {
            for (k, val) in dict {
                // Stream `/Length` is recomputed directly from `data.len()` during serialization.
                if k.as_slice() == b"Length" {
                    continue;
                }
                enqueue_refs(
                    val,
                    selected_page_nums,
                    all_page_nums,
                    id_map,
                    next_new_id,
                    queue,
                );
            }
        }
        _ => {}
    }
}

fn rewrite_refs(obj: &PdfObj, id_map: &HashMap<u32, u32>) -> PdfObj {
    match obj {
        PdfObj::Ref((num, _gen)) => id_map
            .get(num)
            .map_or(PdfObj::Null, |&mapped| PdfObj::Ref((mapped, 0))),
        PdfObj::Array(arr) => {
            PdfObj::Array(arr.iter().map(|item| rewrite_refs(item, id_map)).collect())
        }
        PdfObj::Dict(dict) => {
            let mut out = BTreeMap::new();
            for (k, v) in dict {
                let mapped = rewrite_refs(v, id_map);
                if mapped != PdfObj::Null {
                    out.insert(k.clone(), mapped);
                }
            }
            PdfObj::Dict(out)
        }
        PdfObj::Stream { dict, data } => {
            let mut out_dict = BTreeMap::new();
            for (k, v) in dict {
                if k.as_slice() == b"Length" {
                    continue;
                }
                let mapped = rewrite_refs(v, id_map);
                if mapped != PdfObj::Null {
                    out_dict.insert(k.clone(), mapped);
                }
            }
            out_dict.insert(
                b"Length".to_vec(),
                PdfObj::Int(i64::try_from(data.len()).unwrap_or(0)),
            );
            PdfObj::Stream {
                dict: out_dict,
                data: data.clone(),
            }
        }
        other => other.clone(),
    }
}

fn build_info_dict(doc: &PdfDocument, section_title: Option<&str>) -> Option<PdfDict> {
    let mut out = BTreeMap::new();
    if let Some(info_ref) = doc.trailer().get(b"Info".as_slice()) {
        if let Ok(resolved) = doc.resolve(info_ref) {
            if let Some(src_dict) = resolved.as_dict() {
                for key in [
                    b"Title".as_slice(),
                    b"Author".as_slice(),
                    b"Subject".as_slice(),
                    b"Keywords".as_slice(),
                    b"Creator".as_slice(),
                    b"Producer".as_slice(),
                ] {
                    if let Some(val) = src_dict.get(key) {
                        if let Ok(v) = doc.resolve(val) {
                            if matches!(v, PdfObj::Str(_)) {
                                out.insert(key.to_vec(), v);
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(title) = section_title {
        out.insert(b"Title".to_vec(), PdfObj::Str(encode_pdf_text(title)));
    }

    (!out.is_empty()).then_some(out)
}

/// Serializes numbered objects `1..max_id` into a standards-compliant PDF 1.7 binary buffer.
pub fn serialize_pdf_document(
    objects: &BTreeMap<u32, PdfObj>,
    max_id_exclusive: u32,
    catalog_id: u32,
    info_id: Option<u32>,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4096);
    // Standard PDF header + 4 high-bit binary comment per ISO 32000-1 §7.5.2.
    buf.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: BTreeMap<u32, usize> = BTreeMap::new();
    for id in 1..max_id_exclusive {
        if let Some(obj) = objects.get(&id) {
            offsets.insert(id, buf.len());
            let _ = writeln!(buf, "{id} 0 obj");
            serialize_object(obj, &mut buf);
            buf.extend_from_slice(b"\nendobj\n");
        }
    }

    let xref_offset = buf.len();
    let _ = writeln!(buf, "xref\n0 {max_id_exclusive}");
    // Object 0 free entry (exactly 20 bytes: `0000000000 65535 f \n`)
    buf.extend_from_slice(b"0000000000 65535 f \n");
    for id in 1..max_id_exclusive {
        if let Some(&off) = offsets.get(&id) {
            let _ = writeln!(buf, "{off:010} 00000 n ");
        } else {
            buf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }

    let mut trailer: PdfDict = BTreeMap::new();
    trailer.insert(b"Size".to_vec(), PdfObj::Int(i64::from(max_id_exclusive)));
    trailer.insert(b"Root".to_vec(), PdfObj::Ref((catalog_id, 0)));
    if let Some(info) = info_id {
        trailer.insert(b"Info".to_vec(), PdfObj::Ref((info, 0)));
    }

    buf.extend_from_slice(b"trailer\n");
    serialize_dict(&trailer, &mut buf);
    let _ = write!(buf, "\nstartxref\n{xref_offset}\n%%EOF\n");
    buf
}

/// Serializes a single [`PdfObj`] into `buf`.
pub fn serialize_object(obj: &PdfObj, buf: &mut Vec<u8>) {
    match obj {
        PdfObj::Null => buf.extend_from_slice(b"null"),
        PdfObj::Bool(true) => buf.extend_from_slice(b"true"),
        PdfObj::Bool(false) => buf.extend_from_slice(b"false"),
        PdfObj::Int(n) => {
            let _ = write!(buf, "{n}");
        }
        PdfObj::Real(r) => {
            // Avoid scientific notation in PDF reals.
            let formatted = format!("{r:.6}");
            let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
            if trimmed.is_empty() || trimmed == "-" {
                buf.extend_from_slice(b"0");
            } else {
                buf.extend_from_slice(trimmed.as_bytes());
            }
        }
        PdfObj::Name(name) => serialize_name(name, buf),
        PdfObj::Str(bytes) => serialize_string(bytes, buf),
        PdfObj::Array(items) => {
            buf.push(b'[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    buf.push(b' ');
                }
                serialize_object(item, buf);
            }
            buf.push(b']');
        }
        PdfObj::Dict(dict) => serialize_dict(dict, buf),
        PdfObj::Stream { dict, data } => {
            let mut d = dict.clone();
            d.insert(
                b"Length".to_vec(),
                PdfObj::Int(i64::try_from(data.len()).unwrap_or(0)),
            );
            serialize_dict(&d, buf);
            buf.extend_from_slice(b"\nstream\n");
            buf.extend_from_slice(data);
            buf.extend_from_slice(b"\nendstream");
        }
        PdfObj::Ref((num, gen)) => {
            let _ = write!(buf, "{num} {gen} R");
        }
    }
}

fn serialize_name(name: &[u8], buf: &mut Vec<u8>) {
    buf.push(b'/');
    for &b in name {
        if !(0x21..=0x7E).contains(&b)
            || b == b'#'
            || matches!(
                b,
                b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
            )
        {
            let _ = write!(buf, "#{b:02X}");
        } else {
            buf.push(b);
        }
    }
}

fn serialize_string(bytes: &[u8], buf: &mut Vec<u8>) {
    // Emit hex string for UTF-16 BOM or arbitrary binary strings; literal string for printable ASCII.
    let printable_ascii = bytes
        .iter()
        .all(|&b| (0x20..=0x7E).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t'));
    if printable_ascii {
        buf.push(b'(');
        for &b in bytes {
            match b {
                b'(' => buf.extend_from_slice(b"\\("),
                b')' => buf.extend_from_slice(b"\\)"),
                b'\\' => buf.extend_from_slice(b"\\\\"),
                b'\n' => buf.extend_from_slice(b"\\n"),
                b'\r' => buf.extend_from_slice(b"\\r"),
                b'\t' => buf.extend_from_slice(b"\\t"),
                other => buf.push(other),
            }
        }
        buf.push(b')');
    } else {
        buf.push(b'<');
        for &b in bytes {
            let _ = write!(buf, "{b:02X}");
        }
        buf.push(b'>');
    }
}

fn serialize_dict(dict: &PdfDict, buf: &mut Vec<u8>) {
    buf.extend_from_slice(b"<<");
    for (k, v) in dict {
        buf.push(b' ');
        serialize_name(k, buf);
        buf.push(b' ');
        serialize_object(v, buf);
    }
    buf.extend_from_slice(b" >>");
}

/// Atomically writes `bytes` to `target` via a sibling temporary file + rename.
/// Cleans up the temporary file if writing fails so corrupt truncated files never remain.
pub fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let target_str = target.display().to_string();
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!(
        ".pdf_splitter_tmp_{pid}_{seq}_{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("out.pdf")
    );
    let tmp_path = parent.join(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::output_io(&target_str, &err));
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::output_io(&target_str, &err));
    }

    Ok(())
}

#[allow(dead_code)]
fn _assert_obj_id_type(_id: ObjId) {}
