//! XLIFF 2.0 for translation vendors (spec v1.2, translation workflow).
//!
//! * [`write`] makes one XLIFF 2.0 document: one `<file>` per item, one
//!   `<unit>` per translatable field (`text` and `markdown`), the source's
//!   text and, when the item already has a translation, its text as the
//!   target. The file's `id` records the item's type, id and the source's
//!   version (`article.12.v7`), the unit's `id` the field, so an import
//!   finds what each unit belongs to and whether the source changed since.
//!   Ids are used rather than extension attributes because every
//!   translation tool keeps ids.
//! * [`parse`] reads one back. The file is untrusted: it is read with a
//!   pull parser that never expands entities (only the five predefined
//!   ones and character references are resolved), a `<!DOCTYPE>` or a
//!   processing instruction refuses the file (so no DTD, no external
//!   entity), and it is bounded in bytes, nesting, units and text per
//!   unit. Inline codes the export never writes (`<ph>`, `<sc>`, …)
//!   refuse the unit's file; `<mrk>` and `<pc>` are read through.
//! * [`zip`] and [`unzip`]: an export of several types is a zip of one
//!   XLIFF file per type; an import may be a zip of XLIFF files. Only
//!   stored and deflated entries, no zip64, no encryption, bounded in
//!   entries and inflated bytes (a zip bomb stops at the limit).
//!
//! What the units' text may contain is checked by the content store's
//! save, as for the editor's input; Markdown is rendered through the same
//! sanitiser as every other stored Markdown (`sanitize`).

use std::io::Read;

use quick_xml::events::Event;

/// XLIFF 2.0's namespace.
pub const NS: &str = "urn:oasis:names:tc:xliff:document:2.0";

/// Nesting depth past which a file is refused (the export nests six deep).
const MAX_DEPTH: usize = 32;

/// How much an import may hold.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes of the upload, and of all XLIFF inflated from a zip.
    pub max_bytes: usize,
    /// Units in all.
    pub max_units: usize,
}

impl Limits {
    /// The machine's CSV import limits (`engine_core::limits`): an import
    /// of either kind holds about the same.
    pub fn for_machine() -> Limits {
        let l = crate::csv::Limits::for_machine();
        Limits {
            max_bytes: l.max_bytes,
            max_units: l.max_rows,
        }
    }
}

/// One item to export.
#[derive(Debug, Clone)]
pub struct ExportItem {
    pub item_type: String,
    pub id: i64,
    /// The source's version now.
    pub version: i32,
    /// A label for translators (the title), written as a note.
    pub label: String,
    pub units: Vec<ExportUnit>,
}

#[derive(Debug, Clone)]
pub struct ExportUnit {
    pub field: String,
    pub markdown: bool,
    pub source: String,
    /// The translation's text, when there is one.
    pub target: Option<String>,
}

/// One unit read from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub item_type: String,
    pub item: i64,
    /// The source's version when it was exported.
    pub version: i32,
    pub field: String,
    pub source: String,
    /// `None` when the unit has no target (not translated).
    pub target: Option<String>,
}

/// A parsed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doc {
    pub src_lang: String,
    pub trg_lang: String,
    pub units: Vec<Unit>,
}

fn esc(s: &str) -> std::borrow::Cow<'_, str> {
    quick_xml::escape::escape(s)
}

/// The `<file>` id of an item: `<type>.<id>.v<version>`.
pub fn file_id(item_type: &str, id: i64, version: i32) -> String {
    format!("{item_type}.{id}.v{version}")
}

/// The type, id and version of a `<file>` id.
fn parse_file_id(s: &str) -> Option<(String, i64, i32)> {
    let mut it = s.rsplitn(3, '.');
    let v = it.next()?.strip_prefix('v')?.parse().ok()?;
    let id = it.next()?.parse().ok()?;
    let ty = it.next()?;
    let ok = !ty.is_empty()
        && ty.len() <= 64
        && ty
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then(|| (ty.to_string(), id, v))
}

/// One XLIFF 2.0 document from `src` into `trg`.
pub fn write(src: &str, trg: &str, items: &[ExportItem]) -> String {
    let mut o = String::with_capacity(
        512 + items
            .iter()
            .flat_map(|i| &i.units)
            .map(|u| 160 + u.source.len() * 2)
            .sum::<usize>(),
    );
    o.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    o.push_str(&format!(
        "<xliff xmlns=\"{NS}\" version=\"2.0\" srcLang=\"{}\" trgLang=\"{}\">\n",
        esc(src),
        esc(trg)
    ));
    for it in items {
        o.push_str(&format!(
            " <file id=\"{}\" original=\"{}/{}\">\n",
            esc(&file_id(&it.item_type, it.id, it.version)),
            esc(&it.item_type),
            it.id
        ));
        if !it.label.is_empty() {
            o.push_str(&format!(
                "  <notes><note category=\"title\">{}</note></notes>\n",
                esc(&it.label)
            ));
        }
        for u in &it.units {
            o.push_str(&format!("  <unit id=\"{}\">\n", esc(&u.field)));
            if u.markdown {
                o.push_str(
                    "   <notes><note category=\"format\">Markdown: keep its marks (#, *, [text](link)) as they are.</note></notes>\n",
                );
            }
            o.push_str("   <segment>\n    <source xml:space=\"preserve\">");
            o.push_str(&esc(&u.source));
            o.push_str("</source>\n");
            if let Some(t) = &u.target {
                o.push_str("    <target xml:space=\"preserve\">");
                o.push_str(&esc(t));
                o.push_str("</target>\n");
            }
            o.push_str("   </segment>\n  </unit>\n");
        }
        o.push_str(" </file>\n");
    }
    o.push_str("</xliff>\n");
    o
}

/// Where the reader is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum In {
    Source,
    Target,
}

struct OpenUnit {
    field: String,
    source: String,
    target: Option<String>,
    /// Inside `<source>`/`<target>`, and the depth it opened at.
    text: Option<(In, usize)>,
}

/// Read one XLIFF 2.0 file (see the module for what is refused).
pub fn parse(bytes: &[u8], limits: &Limits) -> Result<Doc, String> {
    if bytes.len() > limits.max_bytes {
        return Err(format!(
            "the file is over {} KiB, the most this server takes per import",
            limits.max_bytes / 1024
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "the file is not UTF-8 text".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut r = quick_xml::Reader::from_str(text);
    {
        let c = r.config_mut();
        c.check_end_names = true;
        c.check_comments = true;
        c.allow_unmatched_ends = false;
        c.expand_empty_elements = false;
    }
    let mut depth = 0usize;
    let mut stack: Vec<String> = Vec::new();
    let mut doc = Doc {
        src_lang: String::new(),
        trg_lang: String::new(),
        units: Vec::new(),
    };
    let mut seen_root = false;
    let mut file: Option<(String, i64, i32)> = None;
    let mut unit: Option<OpenUnit> = None;
    let mut seen = std::collections::HashSet::new();
    // The per-unit bound: no unit holds more than the file.
    let max_text = limits.max_bytes;
    let at = |r: &quick_xml::Reader<&[u8]>| r.buffer_position();
    loop {
        let ev = r
            .read_event()
            .map_err(|e| format!("the file is not well-formed XML (at byte {}): {e}", at(&r)))?;
        match ev {
            Event::Eof => break,
            Event::Decl(d) => {
                if let Some(Ok(enc)) = d.encoding() {
                    let enc = String::from_utf8_lossy(&enc).to_ascii_lowercase();
                    if enc != "utf-8" && enc != "utf8" {
                        return Err(format!("the file says it is `{enc}`; only UTF-8 is read"));
                    }
                }
            }
            Event::DocType(_) => {
                return Err(
                    "the file has a <!DOCTYPE>; XLIFF files have none, and none is read".into(),
                );
            }
            Event::PI(_) => {
                return Err(
                    "the file has a processing instruction (<?…?>), which is not read".into(),
                );
            }
            Event::Comment(_) => {}
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(ev, Event::Empty(_));
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                let attr = |want: &str| -> Result<Option<String>, String> {
                    for a in e.attributes() {
                        let a = a.map_err(|x| format!("a bad attribute in <{name}>: {x}"))?;
                        if a.key.local_name().as_ref() == want.as_bytes()
                            && a.key.prefix().is_none()
                        {
                            let v = a
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map_err(|x| format!("a bad attribute value in <{name}>: {x}"))?;
                            return Ok(Some(v.into_owned()));
                        }
                    }
                    Ok(None)
                };
                if !empty {
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return Err(format!("elements are nested more than {MAX_DEPTH} deep"));
                    }
                }
                let parent = stack.last().map(String::as_str);
                if !seen_root {
                    if name != "xliff" {
                        return Err("this is not an XLIFF file (its root is not <xliff>)".into());
                    }
                    let v = attr("version")?.unwrap_or_default();
                    if v != "2.0" && v != "2.1" {
                        return Err(format!(
                            "this is XLIFF {v}; export again and ask for XLIFF 2.0 back"
                        ));
                    }
                    doc.src_lang = attr("srcLang")?.unwrap_or_default();
                    doc.trg_lang = attr("trgLang")?.unwrap_or_default();
                    if doc.trg_lang.is_empty() {
                        return Err("the file does not say its target language (trgLang)".into());
                    }
                    seen_root = true;
                } else if let Some(u) = unit.as_mut().filter(|u| u.text.is_some()) {
                    // Inline content of <source>/<target>.
                    match name.as_str() {
                        "mrk" | "pc" => {}
                        other => {
                            return Err(format!(
                                "unit `{}` has an inline <{other}>, which this site never writes; translate the text only",
                                u.field
                            ));
                        }
                    }
                } else {
                    match (parent, name.as_str()) {
                        (Some("xliff"), "file") => {
                            let id = attr("id")?.unwrap_or_default();
                            file = Some(parse_file_id(&id).ok_or_else(|| {
                                format!("<file id=\"{id}\"> was not made by this site's export")
                            })?);
                        }
                        (Some("file"), "unit") => {
                            let field = attr("id")?.unwrap_or_default();
                            if field.is_empty() || field.len() > 64 {
                                return Err("a <unit> without a usable id".into());
                            }
                            unit = Some(OpenUnit {
                                field,
                                source: String::new(),
                                target: None,
                                text: None,
                            });
                        }
                        (Some("segment" | "ignorable"), "source" | "target") => {
                            let u = unit.as_mut().ok_or("a <source> outside a <unit>")?;
                            let w = if name == "source" {
                                In::Source
                            } else {
                                In::Target
                            };
                            if w == In::Target && u.target.is_none() {
                                u.target = Some(String::new());
                            }
                            if !empty {
                                u.text = Some((w, depth));
                            }
                        }
                        (Some("file"), "group") => {
                            return Err(
                                "<group> is not read; export again and keep the file's layout"
                                    .into(),
                            );
                        }
                        _ => {}
                    }
                }
                if !empty {
                    stack.push(name);
                }
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if let Some(u) = unit.as_mut()
                    && let Some((_, d)) = u.text
                    && d == depth
                {
                    u.text = None;
                }
                match name.as_str() {
                    "unit" if stack.len() >= 2 && stack[stack.len() - 2] == "file" => {
                        let u = unit.take().ok_or("an unmatched </unit>")?;
                        let (ty, id, v) = file.clone().ok_or("a <unit> outside a <file>")?;
                        if !seen.insert((ty.clone(), id, u.field.clone())) {
                            return Err(format!(
                                "{ty} #{id}: the field `{}` is given twice",
                                u.field
                            ));
                        }
                        if doc.units.len() >= limits.max_units {
                            return Err(format!(
                                "the file has more than {} units, the most this server takes per import",
                                limits.max_units
                            ));
                        }
                        doc.units.push(Unit {
                            item_type: ty,
                            item: id,
                            version: v,
                            field: u.field,
                            source: u.source,
                            target: u.target,
                        });
                    }
                    "file" if stack.len() == 2 => file = None,
                    _ => {}
                }
                stack.pop();
                depth = depth.saturating_sub(1);
            }
            Event::Text(t) => {
                if let Some(u) = unit.as_mut()
                    && let Some((w, _)) = u.text
                {
                    let s = t
                        .xml10_content()
                        .map_err(|e| format!("bad text in unit `{}`: {e}", u.field))?;
                    push(u, w, &s, max_text)?;
                }
            }
            Event::CData(t) => {
                if let Some(u) = unit.as_mut()
                    && let Some((w, _)) = u.text
                {
                    let s = std::str::from_utf8(&t)
                        .map_err(|_| format!("bad text in unit `{}`", u.field))?
                        .to_string();
                    push(u, w, &s, max_text)?;
                }
            }
            Event::GeneralRef(g) => {
                let ch: String = if g.is_char_ref() {
                    match g.resolve_char_ref() {
                        Ok(Some(c)) => c.to_string(),
                        _ => return Err("a bad character reference (&#…;)".into()),
                    }
                } else {
                    let n = g.decode().map_err(|e| e.to_string())?;
                    match quick_xml::escape::resolve_predefined_entity(&n) {
                        Some(s) => s.to_string(),
                        None => {
                            return Err(format!(
                                "the entity `&{n};` is not one of XML's five; entities are not expanded"
                            ));
                        }
                    }
                };
                if let Some(u) = unit.as_mut()
                    && let Some((w, _)) = u.text
                {
                    push(u, w, &ch, max_text)?;
                }
            }
        }
    }
    if !seen_root {
        return Err("the file is empty".into());
    }
    Ok(doc)
}

fn push(u: &mut OpenUnit, w: In, s: &str, max: usize) -> Result<(), String> {
    let buf = match w {
        In::Source => &mut u.source,
        In::Target => u.target.get_or_insert_with(String::new),
    };
    if buf.len() + s.len() > max {
        return Err(format!("unit `{}` is too long", u.field));
    }
    buf.push_str(s);
    Ok(())
}

// ---- zip ------------------------------------------------------------------

/// A zip of `(name, bytes)`, each deflated.
pub fn zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let mut enc =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(data).expect("deflating into memory");
        let packed = enc.finish().expect("deflating into memory");
        let crc = crc32fast::hash(data);
        let offset = out.len() as u32;
        let header = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend_from_slice(&sig.to_le_bytes());
            if central {
                h.extend_from_slice(&20u16.to_le_bytes()); // made by
            }
            h.extend_from_slice(&20u16.to_le_bytes()); // needed
            h.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
            h.extend_from_slice(&8u16.to_le_bytes()); // deflate
            h.extend_from_slice(&0u16.to_le_bytes()); // time
            h.extend_from_slice(&0x21u16.to_le_bytes()); // date: 1980-01-01
            h.extend_from_slice(&crc.to_le_bytes());
            h.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            h.extend_from_slice(&(data.len() as u32).to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // extra
            if central {
                h.extend_from_slice(&0u16.to_le_bytes()); // comment
                h.extend_from_slice(&0u16.to_le_bytes()); // disk
                h.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
                h.extend_from_slice(&0u32.to_le_bytes()); // external attrs
                h.extend_from_slice(&offset.to_le_bytes());
            }
            h.extend_from_slice(name.as_bytes());
            h
        };
        out.extend_from_slice(&header(0x0403_4b50, false));
        out.extend_from_slice(&packed);
        central.extend_from_slice(&header(0x0201_4b50, true));
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Whether `bytes` look like a zip.
pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
}

/// The `.xlf`/`.xliff` entries of a zip, inflated; other entries are
/// skipped. At most `limits.max_bytes` inflated in all and 1000 entries.
pub fn unzip(bytes: &[u8], limits: &Limits) -> Result<Vec<(String, Vec<u8>)>, String> {
    const MAX_ENTRIES: usize = 1000;
    let bad = || "the zip file is damaged or of a kind not read here".to_string();
    let u16_at = |p: usize| -> Result<usize, String> {
        bytes
            .get(p..p + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
            .ok_or_else(bad)
    };
    let u32_at = |p: usize| -> Result<usize, String> {
        bytes
            .get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .ok_or_else(bad)
    };
    // The end record: in the last 22 + 65535 bytes.
    let from = bytes.len().saturating_sub(22 + 65_535);
    let eocd = (from..bytes.len().saturating_sub(21))
        .rev()
        .find(|&p| bytes[p..].starts_with(b"PK\x05\x06"))
        .ok_or_else(bad)?;
    let n = u16_at(eocd + 10)?;
    let mut p = u32_at(eocd + 16)?;
    if n > MAX_ENTRIES {
        return Err(format!("the zip has more than {MAX_ENTRIES} files"));
    }
    let mut out = Vec::new();
    let mut total = 0usize;
    for _ in 0..n {
        if u32_at(p)? != 0x0201_4b50 {
            return Err(bad());
        }
        let flags = u16_at(p + 8)?;
        let method = u16_at(p + 10)?;
        let crc = u32_at(p + 16)? as u32;
        let packed = u32_at(p + 20)?;
        let size = u32_at(p + 24)?;
        let (nl, el, cl) = (u16_at(p + 28)?, u16_at(p + 30)?, u16_at(p + 32)?);
        let local = u32_at(p + 42)?;
        let name = bytes.get(p + 46..p + 46 + nl).ok_or_else(bad)?;
        let name = String::from_utf8_lossy(name).into_owned();
        p += 46 + nl + el + cl;
        let lower = name.to_ascii_lowercase();
        if name.ends_with('/') || !(lower.ends_with(".xlf") || lower.ends_with(".xliff")) {
            continue;
        }
        if flags & 1 != 0 {
            return Err(format!("`{name}` in the zip is encrypted"));
        }
        if packed == 0xFFFF_FFFF || size == 0xFFFF_FFFF {
            return Err(bad());
        }
        if total + size > limits.max_bytes {
            return Err(format!(
                "the zip holds over {} KiB of XLIFF, the most this server takes per import",
                limits.max_bytes / 1024
            ));
        }
        if u32_at(local)? != 0x0403_4b50 {
            return Err(bad());
        }
        let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
        let data = bytes.get(start..start + packed).ok_or_else(bad)?;
        let mut buf = Vec::with_capacity(size);
        match method {
            0 => buf.extend_from_slice(data),
            8 => {
                // Read one byte past the stated size: more means it lied.
                flate2::read::DeflateDecoder::new(data)
                    .take(size as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(|_| bad())?;
            }
            _ => {
                return Err(format!(
                    "`{name}` in the zip is packed in a way not read here"
                ));
            }
        }
        if buf.len() != size || crc32fast::hash(&buf) != crc {
            return Err(bad());
        }
        total += size;
        out.push((name, buf));
    }
    if out.is_empty() {
        return Err("the zip has no .xlf file".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Limits = Limits {
        max_bytes: 1 << 20,
        max_units: 100,
    };

    fn sample() -> Vec<ExportItem> {
        vec![ExportItem {
            item_type: "article".into(),
            id: 12,
            version: 7,
            label: "Hello <world> & you".into(),
            units: vec![
                ExportUnit {
                    field: "title".into(),
                    markdown: false,
                    source: "Hello <world> & \"you\"".into(),
                    target: None,
                },
                ExportUnit {
                    field: "body".into(),
                    markdown: true,
                    source: "# Hi\n\n*a*  b\r\n".into(),
                    target: Some("# Cześć".into()),
                },
            ],
        }]
    }

    #[test]
    fn round_trip() {
        let x = write("en", "pl", &sample());
        let d = parse(x.as_bytes(), &L).unwrap();
        assert_eq!(d.src_lang, "en");
        assert_eq!(d.trg_lang, "pl");
        assert_eq!(d.units.len(), 2);
        assert_eq!(d.units[0].item_type, "article");
        assert_eq!(d.units[0].item, 12);
        assert_eq!(d.units[0].version, 7);
        assert_eq!(d.units[0].source, "Hello <world> & \"you\"");
        assert_eq!(d.units[0].target, None);
        assert_eq!(d.units[1].field, "body");
        assert_eq!(d.units[1].target.as_deref(), Some("# Cześć"));
    }

    #[test]
    fn segments_and_inline_marks_are_joined() {
        let x = format!(
            r#"<xliff xmlns="{NS}" version="2.0" srcLang="en" trgLang="de"><file id="page.3.v1"><unit id="title"><segment><source>A.</source><target>Ein<mrk id="m1">e</mrk> &amp; &#x41;.</target></segment><ignorable><source> </source><target> </target></ignorable><segment state="final"><source>B</source><target><![CDATA[<b>]]></target></segment></unit></file></xliff>"#
        );
        let d = parse(x.as_bytes(), &L).unwrap();
        assert_eq!(d.units[0].target.as_deref(), Some("Eine & A. <b>"));
        assert_eq!(d.units[0].source, "A. B");
    }

    fn refused(x: &str) -> String {
        parse(x.as_bytes(), &L).expect_err(x)
    }

    #[test]
    fn untrusted_input_is_refused() {
        let head = format!(r#"<xliff xmlns="{NS}" version="2.0" srcLang="en" trgLang="de">"#);
        // DTDs, external entities and entity expansion (billion laughs).
        assert!(refused(&format!(
            "<?xml version=\"1.0\"?><!DOCTYPE x [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;\">]>{head}<file id=\"p.1.v1\"><unit id=\"t\"><segment><source>&b;</source></segment></unit></file></xliff>"
        ))
        .contains("DOCTYPE"));
        assert!(
            refused(&format!(
                "<!DOCTYPE x SYSTEM \"file:///etc/passwd\">{head}</xliff>"
            ))
            .contains("DOCTYPE")
        );
        assert!(refused(&format!(
            "{head}<file id=\"p.1.v1\"><unit id=\"t\"><segment><source>&xxe;</source></segment></unit></file></xliff>"
        ))
        .contains("not expanded"));
        assert!(refused(&format!("{head}<?php x ?></xliff>")).contains("processing"));
        // Not XLIFF 2.0, not ours, not well-formed.
        assert!(refused("<xliff version=\"1.2\"></xliff>").contains("1.2"));
        assert!(refused("<html></html>").contains("not an XLIFF"));
        assert!(
            refused(&format!("{head}<file id=\"whatever\"></file></xliff>")).contains("export")
        );
        assert!(
            refused(&format!(
                "{head}<file id=\"p.1.v1\"><unit id=\"t\"></file></xliff>"
            ))
            .contains("well-formed")
        );
        assert!(refused("").contains("empty"));
        assert!(
            parse(&[0xff, 0xfe, 0, 0], &L)
                .unwrap_err()
                .contains("UTF-8")
        );
        assert!(refused("<?xml version=\"1.0\" encoding=\"UTF-16\"?><xliff/>").contains("UTF-8"));
        // Inline codes the export never writes.
        assert!(refused(&format!(
            "{head}<file id=\"p.1.v1\"><unit id=\"t\"><segment><source>a</source><target>b<ph id=\"1\"/></target></segment></unit></file></xliff>"
        ))
        .contains("<ph>"));
        // The same field twice.
        let u = "<unit id=\"t\"><segment><source>a</source></segment></unit>";
        assert!(
            refused(&format!("{head}<file id=\"p.1.v1\">{u}{u}</file></xliff>")).contains("twice")
        );
        // Too deep, too many units, too big.
        let deep = format!("{head}{}{}</xliff>", "<a>".repeat(40), "</a>".repeat(40));
        assert!(refused(&deep).contains("nested"));
        let many: String = (0..101)
            .map(|i| format!("<unit id=\"f{i}\"><segment><source>a</source></segment></unit>"))
            .collect();
        assert!(
            refused(&format!("{head}<file id=\"p.1.v1\">{many}</file></xliff>")).contains("units")
        );
        let small = Limits {
            max_bytes: 64,
            max_units: 10,
        };
        assert!(
            parse(write("en", "de", &sample()).as_bytes(), &small)
                .unwrap_err()
                .contains("KiB")
        );
    }

    /// Fuzz-style: every prefix of a valid file, and the file with each
    /// byte replaced by markup characters, parse or are refused without a
    /// panic, and never yield a unit outside the file's own ids.
    #[test]
    fn mangled_files_never_panic() {
        let x = write("en", "pl", &sample());
        let b = x.as_bytes();
        for n in 0..b.len() {
            let _ = parse(&b[..n], &L);
        }
        let mut seed: u32 = 0x9e37_79b9;
        for _ in 0..4000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let mut m = b.to_vec();
            let at = seed as usize % m.len();
            let marks = b"<>&;/\"'=!?[]x\x00\xff";
            m[at] = marks[(seed >> 8) as usize % marks.len()];
            if let Ok(d) = parse(&m, &L) {
                assert!(d.units.len() <= 2);
            }
        }
    }

    #[test]
    fn zip_round_trip_and_limits() {
        let a = write("en", "pl", &sample()).into_bytes();
        let z = zip(&[
            ("article.xlf".into(), a.clone()),
            ("page.xlf".into(), b"x".to_vec()),
        ]);
        assert!(is_zip(&z));
        let got = unzip(&z, &L).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1, a);
        // A zip bomb stops at the limit.
        let big = vec![b' '; 200_000];
        let z = zip(&[("big.xlf".into(), big)]);
        assert!(z.len() < 2000);
        let small = Limits {
            max_bytes: 100_000,
            max_units: 10,
        };
        assert!(unzip(&z, &small).unwrap_err().contains("KiB"));
        // Damaged zips are refused, never a panic.
        for n in 0..z.len() {
            let _ = unzip(&z[..n], &L);
        }
        let mut m = zip(&[("a.xlf".into(), a)]);
        let mid = m.len() / 3;
        m[mid] ^= 0x55;
        assert!(unzip(&m, &L).is_err());
    }

    #[test]
    fn file_ids() {
        assert_eq!(
            parse_file_id("blog_post.12.v3"),
            Some(("blog_post".into(), 12, 3))
        );
        assert_eq!(parse_file_id("a.b.12.v3"), None);
        assert_eq!(parse_file_id("Article.1.v1"), None);
        assert_eq!(parse_file_id("article.x.v1"), None);
    }
}
