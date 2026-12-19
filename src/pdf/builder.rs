//! Pure-Rust programmatic PDF fixture builder for unit, integration, and formal tests.
//!
//! Capable of generating:
//! - Multi-page PDFs with distinct page content markers (`BT /F1 12 Tf (Page N) Tj ET`)
//! - Arbitrarily nested outline hierarchies (`/Outlines` with `/First`, `/Last`, `/Next`, `/Prev`)
//! - Named destinations (`/Names -> /Dests` Name Tree) and `/GoTo` actions
//! - Document `/Info` metadata
//! - PDF 1.5+ compressed `/ObjStm` + `/XRef` stream documents (with PNG Up `/Predictor 12`).

use std::collections::BTreeMap;

use crate::pdf::inflate::zlib_compress_stored;
use crate::pdf::object::{encode_pdf_text, PdfDict, PdfObj};
use crate::pdf::writer::{serialize_object, serialize_pdf_document};

/// Tree node representing an outline bookmark to embed in a generated test PDF.
#[derive(Debug, Clone)]
pub struct OutlineSpec {
    pub title: String,
    pub page_index: usize,
    pub children: Vec<OutlineSpec>,
    pub use_named_dest: bool,
}

impl OutlineSpec {
    /// Creates a leaf bookmark pointing directly to `page_index` (0-based).
    #[must_use]
    pub fn new(title: impl Into<String>, page_index: usize) -> Self {
        Self {
            title: title.into(),
            page_index,
            children: Vec::new(),
            use_named_dest: false,
        }
    }

    /// Creates a parent bookmark with nested `children`.
    #[must_use]
    pub fn with_children(
        title: impl Into<String>,
        page_index: usize,
        children: Vec<OutlineSpec>,
    ) -> Self {
        Self {
            title: title.into(),
            page_index,
            children,
            use_named_dest: false,
        }
    }

    /// Configures this bookmark to reference its target page via `/Names -> /Dests` Name Tree.
    #[must_use]
    pub fn named(mut self) -> Self {
        self.use_named_dest = true;
        self
    }
}

/// Builder for creating test & benchmark PDF files in memory.
#[derive(Debug, Clone, Default)]
pub struct PdfBuilder {
    page_labels: Vec<String>,
    outlines: Vec<OutlineSpec>,
    title: Option<String>,
    author: Option<String>,
}

impl PdfBuilder {
    /// Creates a builder with `num_pages` sequentially labeled pages (`"Page 0"`, `"Page 1"`, ...).
    #[must_use]
    pub fn with_pages(num_pages: usize) -> Self {
        let page_labels = (0..num_pages).map(|i| format!("Page {i}")).collect();
        Self {
            page_labels,
            outlines: Vec::new(),
            title: None,
            author: None,
        }
    }

    /// Appends a top-level outline bookmark tree.
    #[must_use]
    pub fn outline(mut self, spec: OutlineSpec) -> Self {
        self.outlines.push(spec);
        self
    }

    /// Sets `/Info` `/Title` and `/Author`.
    #[must_use]
    pub fn metadata(mut self, title: impl Into<String>, author: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self.author = Some(author.into());
        self
    }

    /// Builds a standard PDF 1.7 document byte buffer.
    #[must_use]
    pub fn build(&self) -> Vec<u8> {
        let (objects, next_id, catalog_id, info_id) = self.assemble_objects();
        serialize_pdf_document(&objects, next_id, catalog_id, info_id)
    }

    /// Builds a PDF 1.5+ document where dictionary objects are packed inside a compressed
    /// `/Type /ObjStm` stream and indexed by a `/Type /XRef` stream with PNG Up `/Predictor 12`!
    #[must_use]
    pub fn build_pdf15_compressed(&self) -> Vec<u8> {
        let (objects, next_id, catalog_id, info_id) = self.assemble_objects();

        // Separate stream objects (must stay uncompressed top-level) from non-stream objects
        // (packed into `/ObjStm`).
        let mut non_stream_ids = Vec::new();
        let mut stream_ids = Vec::new();
        for (&id, obj) in &objects {
            if matches!(obj, PdfObj::Stream { .. }) {
                stream_ids.push(id);
            } else {
                non_stream_ids.push(id);
            }
        }

        let objstm_id = next_id;
        let xref_stm_id = next_id + 1;
        let total_size = xref_stm_id + 1;

        // Build `/ObjStm` payload: `<id1> <rel_off1> <id2> <rel_off2> ... <first_obj_bytes>...`
        let mut obj_bodies: Vec<(u32, usize, Vec<u8>)> = Vec::with_capacity(non_stream_ids.len());
        let mut concat_bodies = Vec::new();
        for &id in &non_stream_ids {
            let rel_off = concat_bodies.len();
            let mut single = Vec::new();
            serialize_object(&objects[&id], &mut single);
            concat_bodies.extend_from_slice(&single);
            concat_bodies.push(b'\n');
            obj_bodies.push((id, rel_off, single));
        }

        let mut header_bytes = Vec::new();
        for &(id, rel_off, _) in &obj_bodies {
            header_bytes.extend_from_slice(format!("{id} {rel_off} ").as_bytes());
        }
        let first_offset = header_bytes.len();
        let mut objstm_raw = header_bytes;
        objstm_raw.extend_from_slice(&concat_bodies);
        let objstm_compressed = zlib_compress_stored(&objstm_raw);

        let mut objstm_dict: PdfDict = BTreeMap::new();
        objstm_dict.insert(b"Type".to_vec(), PdfObj::Name(b"ObjStm".to_vec()));
        objstm_dict.insert(
            b"N".to_vec(),
            PdfObj::Int(i64::try_from(non_stream_ids.len()).unwrap_or(0)),
        );
        objstm_dict.insert(
            b"First".to_vec(),
            PdfObj::Int(i64::try_from(first_offset).unwrap_or(0)),
        );
        objstm_dict.insert(b"Filter".to_vec(), PdfObj::Name(b"FlateDecode".to_vec()));

        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

        let mut uncompressed_offsets: BTreeMap<u32, usize> = BTreeMap::new();
        for &id in &stream_ids {
            uncompressed_offsets.insert(id, buf.len());
            buf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            serialize_object(&objects[&id], &mut buf);
            buf.extend_from_slice(b"\nendobj\n");
        }

        // Write `/ObjStm` object
        uncompressed_offsets.insert(objstm_id, buf.len());
        buf.extend_from_slice(format!("{objstm_id} 0 obj\n").as_bytes());
        serialize_object(
            &PdfObj::Stream {
                dict: objstm_dict,
                data: objstm_compressed,
            },
            &mut buf,
        );
        buf.extend_from_slice(b"\nendobj\n");

        // Record offset of `/XRef` stream itself!
        let xref_offset = buf.len();
        uncompressed_offsets.insert(xref_stm_id, xref_offset);

        // Map `id -> index_in_objstm`
        let mut compressed_index: BTreeMap<u32, usize> = BTreeMap::new();
        for (idx, &id) in non_stream_ids.iter().enumerate() {
            compressed_index.insert(id, idx);
        }

        // Encode `/XRef` rows with `/W [1 4 2]` (7 bytes per row) + PNG Up filter (byte `2` prefix)!
        let mut rows: Vec<[u8; 7]> = Vec::with_capacity(total_size as usize);
        for id in 0..total_size {
            if id == 0 {
                rows.push([0, 0, 0, 0, 0, 0xFF, 0xFF]);
            } else if let Some(&off) = uncompressed_offsets.get(&id) {
                let off_bytes = (off as u32).to_be_bytes();
                rows.push([
                    1,
                    off_bytes[0],
                    off_bytes[1],
                    off_bytes[2],
                    off_bytes[3],
                    0,
                    0,
                ]);
            } else if let Some(&idx) = compressed_index.get(&id) {
                let stm_bytes = objstm_id.to_be_bytes();
                let idx_bytes = (idx as u16).to_be_bytes();
                rows.push([
                    2,
                    stm_bytes[0],
                    stm_bytes[1],
                    stm_bytes[2],
                    stm_bytes[3],
                    idx_bytes[0],
                    idx_bytes[1],
                ]);
            } else {
                rows.push([0, 0, 0, 0, 0, 0, 0]);
            }
        }

        // Apply PNG Up filter (`Predictor 12`, `/Columns 7`) row by row.
        let mut png_filtered = Vec::with_capacity(rows.len() * 8);
        let mut prev = [0u8; 7];
        for row in &rows {
            png_filtered.push(2); // PNG Up filter type
            for c in 0..7 {
                png_filtered.push(row[c].wrapping_sub(prev[c]));
            }
            prev = *row;
        }
        let xref_compressed = zlib_compress_stored(&png_filtered);

        let mut decode_parms: PdfDict = BTreeMap::new();
        decode_parms.insert(b"Predictor".to_vec(), PdfObj::Int(12));
        decode_parms.insert(b"Columns".to_vec(), PdfObj::Int(7));

        let mut xref_dict: PdfDict = BTreeMap::new();
        xref_dict.insert(b"Type".to_vec(), PdfObj::Name(b"XRef".to_vec()));
        xref_dict.insert(b"Size".to_vec(), PdfObj::Int(i64::from(total_size)));
        xref_dict.insert(b"Root".to_vec(), PdfObj::Ref((catalog_id, 0)));
        if let Some(info) = info_id {
            xref_dict.insert(b"Info".to_vec(), PdfObj::Ref((info, 0)));
        }
        xref_dict.insert(
            b"W".to_vec(),
            PdfObj::Array(vec![PdfObj::Int(1), PdfObj::Int(4), PdfObj::Int(2)]),
        );
        xref_dict.insert(b"Filter".to_vec(), PdfObj::Name(b"FlateDecode".to_vec()));
        xref_dict.insert(b"DecodeParms".to_vec(), PdfObj::Dict(decode_parms));

        buf.extend_from_slice(format!("{xref_stm_id} 0 obj\n").as_bytes());
        serialize_object(
            &PdfObj::Stream {
                dict: xref_dict,
                data: xref_compressed,
            },
            &mut buf,
        );
        buf.extend_from_slice(format!("\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes());
        buf
    }

    fn assemble_objects(&self) -> (BTreeMap<u32, PdfObj>, u32, u32, Option<u32>) {
        let mut objects: BTreeMap<u32, PdfObj> = BTreeMap::new();
        let catalog_id = 1u32;
        let pages_id = 2u32;
        let font_id = 3u32;
        let mut next_id = 4u32;

        // Shared base font
        let mut font_dict: PdfDict = BTreeMap::new();
        font_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Font".to_vec()));
        font_dict.insert(b"Subtype".to_vec(), PdfObj::Name(b"Type1".to_vec()));
        font_dict.insert(b"BaseFont".to_vec(), PdfObj::Name(b"Helvetica".to_vec()));
        objects.insert(font_id, PdfObj::Dict(font_dict));

        let mut font_map: PdfDict = BTreeMap::new();
        font_map.insert(b"F1".to_vec(), PdfObj::Ref((font_id, 0)));
        let mut inherited_resources: PdfDict = BTreeMap::new();
        inherited_resources.insert(b"Font".to_vec(), PdfObj::Dict(font_map));

        let mut page_ids = Vec::with_capacity(self.page_labels.len());
        for label in &self.page_labels {
            let content_id = next_id;
            let page_id = next_id + 1;
            next_id += 2;

            let stream_bytes = format!("BT /F1 12 Tf 36 700 Td ({label}) Tj ET").into_bytes();
            objects.insert(
                content_id,
                PdfObj::Stream {
                    dict: BTreeMap::new(),
                    data: stream_bytes,
                },
            );

            // Intentionally put `/Resources` and `/MediaBox` on `/Pages` root to exercise
            // ISO 32000-1 page-tree attribute inheritance!
            let mut page_dict: PdfDict = BTreeMap::new();
            page_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Page".to_vec()));
            page_dict.insert(b"Parent".to_vec(), PdfObj::Ref((pages_id, 0)));
            page_dict.insert(b"Contents".to_vec(), PdfObj::Ref((content_id, 0)));
            objects.insert(page_id, PdfObj::Dict(page_dict));
            page_ids.push(page_id);
        }

        let mut pages_dict: PdfDict = BTreeMap::new();
        pages_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Pages".to_vec()));
        pages_dict.insert(
            b"Count".to_vec(),
            PdfObj::Int(i64::try_from(page_ids.len()).unwrap_or(0)),
        );
        pages_dict.insert(
            b"Kids".to_vec(),
            PdfObj::Array(page_ids.iter().map(|&id| PdfObj::Ref((id, 0))).collect()),
        );
        pages_dict.insert(b"Resources".to_vec(), PdfObj::Dict(inherited_resources));
        pages_dict.insert(
            b"MediaBox".to_vec(),
            PdfObj::Array(vec![
                PdfObj::Int(0),
                PdfObj::Int(0),
                PdfObj::Int(612),
                PdfObj::Int(792),
            ]),
        );
        objects.insert(pages_id, PdfObj::Dict(pages_dict));

        let mut named_dest_entries: Vec<PdfObj> = Vec::new();
        let outlines_root_id = if self.outlines.is_empty() {
            None
        } else {
            let root_id = next_id;
            next_id += 1;
            let (first_id, last_id) = build_outline_siblings(
                &self.outlines,
                root_id,
                &page_ids,
                &mut objects,
                &mut next_id,
                &mut named_dest_entries,
            );
            let mut out_root: PdfDict = BTreeMap::new();
            out_root.insert(b"Type".to_vec(), PdfObj::Name(b"Outlines".to_vec()));
            out_root.insert(b"First".to_vec(), PdfObj::Ref((first_id, 0)));
            out_root.insert(b"Last".to_vec(), PdfObj::Ref((last_id, 0)));
            objects.insert(root_id, PdfObj::Dict(out_root));
            Some(root_id)
        };

        let mut catalog_dict: PdfDict = BTreeMap::new();
        catalog_dict.insert(b"Type".to_vec(), PdfObj::Name(b"Catalog".to_vec()));
        catalog_dict.insert(b"Pages".to_vec(), PdfObj::Ref((pages_id, 0)));
        if let Some(out_id) = outlines_root_id {
            catalog_dict.insert(b"Outlines".to_vec(), PdfObj::Ref((out_id, 0)));
        }
        if !named_dest_entries.is_empty() {
            let dests_tree_id = next_id;
            let names_dict_id = next_id + 1;
            next_id += 2;

            let mut dests_tree: PdfDict = BTreeMap::new();
            dests_tree.insert(b"Names".to_vec(), PdfObj::Array(named_dest_entries));
            objects.insert(dests_tree_id, PdfObj::Dict(dests_tree));

            let mut names_dict: PdfDict = BTreeMap::new();
            names_dict.insert(b"Dests".to_vec(), PdfObj::Ref((dests_tree_id, 0)));
            objects.insert(names_dict_id, PdfObj::Dict(names_dict));

            catalog_dict.insert(b"Names".to_vec(), PdfObj::Ref((names_dict_id, 0)));
        }
        objects.insert(catalog_id, PdfObj::Dict(catalog_dict));

        let info_id = if self.title.is_some() || self.author.is_some() {
            let id = next_id;
            next_id += 1;
            let mut info: PdfDict = BTreeMap::new();
            if let Some(t) = &self.title {
                info.insert(b"Title".to_vec(), PdfObj::Str(encode_pdf_text(t)));
            }
            if let Some(a) = &self.author {
                info.insert(b"Author".to_vec(), PdfObj::Str(encode_pdf_text(a)));
            }
            objects.insert(id, PdfObj::Dict(info));
            Some(id)
        } else {
            None
        };

        (objects, next_id, catalog_id, info_id)
    }
}

fn build_outline_siblings(
    specs: &[OutlineSpec],
    parent_id: u32,
    page_ids: &[u32],
    objects: &mut BTreeMap<u32, PdfObj>,
    next_id: &mut u32,
    named_dest_entries: &mut Vec<PdfObj>,
) -> (u32, u32) {
    let ids: Vec<u32> = specs
        .iter()
        .map(|_| {
            let id = *next_id;
            *next_id += 1;
            id
        })
        .collect();

    for (idx, spec) in specs.iter().enumerate() {
        let my_id = ids[idx];
        let mut dict: PdfDict = BTreeMap::new();
        dict.insert(b"Title".to_vec(), PdfObj::Str(encode_pdf_text(&spec.title)));
        dict.insert(b"Parent".to_vec(), PdfObj::Ref((parent_id, 0)));
        if idx > 0 {
            dict.insert(b"Prev".to_vec(), PdfObj::Ref((ids[idx - 1], 0)));
        }
        if idx + 1 < ids.len() {
            dict.insert(b"Next".to_vec(), PdfObj::Ref((ids[idx + 1], 0)));
        }

        if let Some(&target_page_id) = page_ids.get(spec.page_index) {
            let dest_arr = PdfObj::Array(vec![
                PdfObj::Ref((target_page_id, 0)),
                PdfObj::Name(b"Fit".to_vec()),
            ]);
            if spec.use_named_dest {
                let dest_name = format!("dest_{my_id}").into_bytes();
                named_dest_entries.push(PdfObj::Str(dest_name.clone()));
                named_dest_entries.push(dest_arr);
                let mut action: PdfDict = BTreeMap::new();
                action.insert(b"S".to_vec(), PdfObj::Name(b"GoTo".to_vec()));
                action.insert(b"D".to_vec(), PdfObj::Str(dest_name));
                dict.insert(b"A".to_vec(), PdfObj::Dict(action));
            } else {
                dict.insert(b"Dest".to_vec(), dest_arr);
            }
        }

        if !spec.children.is_empty() {
            let (c_first, c_last) = build_outline_siblings(
                &spec.children,
                my_id,
                page_ids,
                objects,
                next_id,
                named_dest_entries,
            );
            dict.insert(b"First".to_vec(), PdfObj::Ref((c_first, 0)));
            dict.insert(b"Last".to_vec(), PdfObj::Ref((c_last, 0)));
        }

        objects.insert(my_id, PdfObj::Dict(dict));
    }

    (ids[0], *ids.last().expect("non-empty outline sibling list"))
}
