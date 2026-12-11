//! Social cards: the image a link preview shows (Open Graph `og:image`,
//! `twitter:card`), drawn at publish from a card template and written as a
//! published PNG file beside the page (DECISIONS.md, "Contrib set and
//! SEO").
//!
//! * **The template** is a small TOML file, `templates/cards/<name>.toml`
//!   (the built-in `cards/default.toml` unless the site has its own): a
//!   size, a background, rectangles and text boxes. Every string in it is
//!   a template expression (`"{{ title }}"`, `"{{ site.name }}"`), so the
//!   words and colours come from the page.
//! * **Drawing** is done by the engine with no outside service: glyphs
//!   from bundled fonts (DejaVu Sans Bold, Noto Sans Bold for Devanagari
//!   and Bengali), text shaped by `harfrust` (joined Arabic, conjuncts) in
//!   Unicode bidirectional order, outlines read by `skrifa` and filled by
//!   `ab_glyph_rasterizer`, the image encoded by the `png` crate (all
//!   pure Rust). The light choice:
//!   an SVG renderer (resvg) would need a font database and some thirty
//!   more crates for the same rectangles and words.
//! * **When:** a page's template calls `social_card(page)`; the call
//!   records the card while a page is being published or built
//!   ([`collect`]), and the publisher or the build draws it after the page
//!   is written, in the `sharing` compartment. Its file is
//!   `/_engine/cards/<page path>.png`; the PNG carries a hash of what it
//!   shows, so an unchanged card is never drawn twice, and a card that
//!   fails keeps its last good copy.

use std::cell::RefCell;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where cards are published.
pub const PREFIX: &str = "/_engine/cards/";

/// The PNG text chunk that holds the card's hash.
pub const HASH_KEY: &str = "hammerwright-card";

/// Bumped when drawing changes, so every card is drawn again.
const DRAWING_VERSION: &str = "2";

/// A text box keeps this much of its text. Drawing shortens what it shows
/// well before this, at a letter's edge and with a `…`.
const MAX_CHARS: usize = 2000;

/// One colour, `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn parse(s: &str) -> Result<Rgb, String> {
        let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
        let h = if h.len() == 3 {
            h.chars().flat_map(|c| [c, c]).collect::<String>()
        } else {
            h.to_string()
        };
        if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("`{s}` is not a colour (#rrggbb)"));
        }
        let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0);
        Ok(Rgb(v(0), v(2), v(4)))
    }
}

/// A card template as written (strings not yet rendered).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    pub background: String,
    #[serde(default)]
    pub rect: Vec<RectT>,
    #[serde(default)]
    pub text: Vec<TextT>,
}

fn default_width() -> u32 {
    1200
}
fn default_height() -> u32 {
    630
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RectT {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub color: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextT {
    pub text: String,
    pub x: u32,
    /// The top of the first line.
    pub y: u32,
    /// The box's width: longer text wraps at spaces.
    pub width: u32,
    /// Font size in pixels.
    pub size: f32,
    /// The text shrinks down to this size to fit `max_lines` (default:
    /// `size`, no shrinking).
    #[serde(default)]
    pub min_size: Option<f32>,
    #[serde(default = "one")]
    pub max_lines: u32,
    pub color: String,
}

fn one() -> u32 {
    1
}

/// A card ready to draw: every string rendered, every colour parsed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    pub background: Rgb,
    pub rects: Vec<Rect>,
    pub texts: Vec<Text>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub color: Rgb,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Text {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub size: f32,
    pub min_size: f32,
    pub max_lines: u32,
    pub color: Rgb,
}

impl Template {
    /// Parse a template's TOML.
    pub fn parse(toml_text: &str) -> Result<Template, String> {
        let t: Template = toml::from_str(toml_text).map_err(|e| e.to_string())?;
        if !(200..=2400).contains(&t.width) || !(100..=2400).contains(&t.height) {
            return Err("width must be 200 to 2400 and height 100 to 2400 pixels".into());
        }
        if t.text.len() + t.rect.len() > 32 {
            return Err("at most 32 rectangles and texts".into());
        }
        for x in &t.text {
            if !(8.0..=400.0).contains(&x.size) {
                return Err("text sizes are 8 to 400 pixels".into());
            }
        }
        Ok(t)
    }

    /// The spec with every string passed through `render` (a template
    /// expression's value) and every colour parsed.
    pub fn resolve(
        &self,
        mut render: impl FnMut(&str) -> Result<String, String>,
    ) -> Result<Spec, String> {
        let mut colour = |s: &str| -> Result<Rgb, String> { Rgb::parse(&render(s)?) };
        let background = colour(&self.background)?;
        let rects = self
            .rect
            .iter()
            .map(|r| {
                Ok(Rect {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                    color: colour(&r.color)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut texts = Vec::new();
        for t in &self.text {
            let color = Rgb::parse(&render(&t.color)?)?;
            let text: String = render(&t.text)?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(MAX_CHARS)
                .collect();
            texts.push(Text {
                text,
                x: t.x,
                y: t.y,
                width: t.width,
                size: t.size,
                min_size: t.min_size.unwrap_or(t.size).min(t.size),
                max_lines: t.max_lines.clamp(1, 8),
                color,
            });
        }
        Ok(Spec {
            width: self.width,
            height: self.height,
            background,
            rects,
            texts,
        })
    }
}

impl Spec {
    /// What identifies this drawing: the spec and the drawing code's
    /// version (16 hex digits of SHA-256).
    pub fn hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let json = serde_json::to_string(self).unwrap_or_default();
        let d = Sha256::digest(format!("{DRAWING_VERSION}\n{json}").as_bytes());
        d.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }
}

/// The card file of the page at `url` (a path ending in `/`): the URL and
/// the output file. `None` for anything that is not a page (a feed, a
/// file).
pub fn location(url: &str) -> Option<(String, PathBuf)> {
    if !url.starts_with('/') || !url.ends_with('/') {
        return None;
    }
    let segs: Vec<String> = url
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
        })
        .filter(|s| !s.is_empty() && !s.starts_with('.'))
        .collect();
    let name = if segs.is_empty() {
        "index".to_string()
    } else {
        segs.join("/")
    };
    let url = format!("{PREFIX}{name}.png");
    let rel = PathBuf::from(url.trim_start_matches('/'));
    Some((url, rel))
}

/// A card a render asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The output file (`_engine/cards/articles/hello.png`).
    pub rel: PathBuf,
    pub spec: Spec,
    pub hash: String,
}

thread_local! {
    static COLLECTED: RefCell<Option<Vec<Request>>> = const { RefCell::new(None) };
}

/// Run `f` (a render that will be written) and return the cards it asked
/// for. Outside `collect` (pages rendered per request) nothing is kept.
pub fn collect<R>(f: impl FnOnce() -> R) -> (R, Vec<Request>) {
    let prev = COLLECTED.with(|c| c.replace(Some(Vec::new())));
    struct Restore(Option<Option<Vec<Request>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                COLLECTED.with(|c| *c.borrow_mut() = prev);
            }
        }
    }
    let mut guard = Restore(Some(prev));
    let r = f();
    let got = COLLECTED
        .with(|c| c.borrow_mut().take())
        .unwrap_or_default();
    if let Some(prev) = guard.0.take() {
        COLLECTED.with(|c| *c.borrow_mut() = prev);
    }
    (r, got)
}

/// Record a card for the render in progress (a no-op outside
/// [`collect`]).
/// Whether a render is collecting cards (one being written): outside
/// [`collect`], `social_card` needs only the card's address.
pub fn collecting() -> bool {
    COLLECTED.with(|c| c.borrow().is_some())
}

pub fn record(req: Request) {
    COLLECTED.with(|c| {
        if let Some(list) = c.borrow_mut().as_mut()
            && !list.iter().any(|r| r.rel == req.rel)
        {
            list.push(req);
        }
    });
}

/// The hash a card's PNG carries, read from its first bytes (`None`: not
/// a card, or no hash).
pub fn hash_in(png_head: &[u8]) -> Option<String> {
    // Signature, then chunks: length (4), type (4), data, CRC (4).
    let mut i = 8;
    while i + 8 <= png_head.len() {
        let len = u32::from_be_bytes(png_head[i..i + 4].try_into().ok()?) as usize;
        let kind = &png_head[i + 4..i + 8];
        let data = png_head.get(i + 8..i + 8 + len)?;
        if kind == b"tEXt" {
            let mut parts = data.splitn(2, |b| *b == 0);
            if parts.next() == Some(HASH_KEY.as_bytes()) {
                return parts
                    .next()
                    .and_then(|v| std::str::from_utf8(v).ok())
                    .map(str::to_string);
            }
        }
        if kind == b"IDAT" {
            return None;
        }
        i += 12 + len;
    }
    None
}

/// Bytes enough to hold a card's header and its hash.
pub const HEAD_BYTES: usize = 128;

#[cfg(feature = "cards")]
mod draw {
    use super::*;
    use std::collections::BTreeMap;
    use std::ops::Range;
    use std::sync::OnceLock;

    use ab_glyph_rasterizer::{Point, Rasterizer, point};
    use harfrust::unicode::{Decomposed, decompose, script};
    use harfrust::{Buffer, Direction, Script, ShapeOptions, ShaperFont};
    use skrifa::font::glyph::outline::{PathElement, PathSink};
    use skrifa::{DrawMemory, Font, GlyphId, ScalerFont};
    use unicode_bidi::ParagraphBidiInfo;
    use unicode_segmentation::UnicodeSegmentation;

    /// The longest text a box lays out, in grapheme clusters.
    const MAX_CLUSTERS: usize = 300;
    /// The code points kept of one grapheme cluster. Any number of
    /// combining marks is one cluster; real writing and emoji stay far
    /// below this.
    const MAX_CLUSTER_CHARS: usize = 32;

    /// The fonts cards draw with, all built into the binary. No card
    /// setting, template, content or upload can name another font file;
    /// keep it so. Each is inflated and parsed the first time a card holds
    /// text in one of its scripts.
    struct Bundled {
        name: &'static str,
        gz: &'static [u8],
        loaded: OnceLock<Result<Font, String>>,
    }

    static FONTS: [Bundled; 3] = [
        Bundled {
            name: "DejaVu Sans Bold",
            gz: include_bytes!("../fonts/DejaVuSans-Bold.ttf.gz"),
            loaded: OnceLock::new(),
        },
        Bundled {
            name: "Noto Sans Devanagari Bold",
            gz: include_bytes!("../fonts/NotoSansDevanagari-Bold.ttf.gz"),
            loaded: OnceLock::new(),
        },
        Bundled {
            name: "Noto Sans Bengali Bold",
            gz: include_bytes!("../fonts/NotoSansBengali-Bold.ttf.gz"),
            loaded: OnceLock::new(),
        },
    ];
    /// Indexes into [`FONTS`].
    const GENERAL: usize = 0;
    const DEVANAGARI: usize = 1;
    const BENGALI: usize = 2;

    fn font(n: usize) -> Result<&'static Font, String> {
        let b = &FONTS[n];
        b.loaded
            .get_or_init(|| {
                use std::io::Read;
                let mut ttf = Vec::new();
                flate2::read::GzDecoder::new(b.gz)
                    .read_to_end(&mut ttf)
                    .map_err(|e| format!("{}: {e}", b.name))?;
                Font::new(ttf, 0).ok_or_else(|| format!("{}: not a font", b.name))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The font made for a character's script. Decided from the character
    /// alone, so a font no card needs is never inflated.
    fn home(c: char) -> usize {
        match c {
            '\u{0900}'..='\u{097F}' | '\u{A8E0}'..='\u{A8FF}' | '\u{1CD0}'..='\u{1CFF}' => {
                DEVANAGARI
            }
            '\u{0980}'..='\u{09FF}' => BENGALI,
            _ => GENERAL,
        }
    }

    /// Characters that shape their neighbours or the line and have no form
    /// of their own (joiners, direction marks, variation selectors).
    fn invisible(c: char) -> bool {
        matches!(c, '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}' | '\u{E0000}'..='\u{E0FFF}')
    }

    /// Whether a font has `c`, as it is or as the parts shaping splits it
    /// into.
    fn has(f: &Font, c: u32) -> bool {
        f.charmap()
            .map_unicode(c)
            .is_some_and(|g| g != GlyphId::NOTDEF)
            || match decompose(c) {
                Some(Decomposed::Singleton(a)) => has(f, a),
                Some(Decomposed::Pair(a, b)) => has(f, a) && has(f, b),
                None => false,
            }
    }

    /// A stretch of text in one script and one font. `font: None` is one
    /// grapheme cluster no font has: it is drawn as one box.
    struct Run {
        range: Range<usize>,
        script: Script,
        font: Option<usize>,
    }

    /// Split `text` into runs, whole grapheme clusters at a time.
    /// Characters every script shares (spaces, digits, punctuation) stay
    /// with the run before them when its font has them.
    fn runs(text: &str) -> Result<Vec<Run>, String> {
        let own = |cluster: &str| {
            cluster
                .chars()
                .map(|c| script(c as u32))
                .find(|s| ![Script::COMMON, Script::INHERITED, Script::UNKNOWN].contains(s))
        };
        let mut runs: Vec<Run> = Vec::new();
        // Shared characters before the first letter belong to its script.
        let first = text.graphemes(true).find_map(|g| own(g).map(|s| (s, g)));
        let mut near = first.map_or((Script::COMMON, GENERAL), |(s, g)| {
            (s, g.chars().next().map_or(GENERAL, home))
        });
        for (at, g) in text.grapheme_indices(true) {
            let range = at..at + g.len();
            // The base decides; a mark its font lacks shows as that font's
            // own "no glyph" box.
            let base = g.chars().find(|c| !invisible(*c));
            let own_script = own(g);
            let mut chosen = None;
            if let Some(c) = base {
                let mut tries = [home(c), GENERAL];
                if own_script.is_none() {
                    tries = [near.1, home(c)];
                }
                for n in tries {
                    if has(font(n)?, c as u32) {
                        chosen = Some(n);
                        break;
                    }
                }
            } else {
                chosen = Some(near.1);
            }
            let script = own_script.unwrap_or(near.0);
            if let Some(n) = chosen {
                near = (script, if own_script.is_some() { n } else { near.1 });
                if let Some(last) = runs.last_mut()
                    && last.font == chosen
                    && last.script == script
                {
                    last.range.end = range.end;
                    continue;
                }
            }
            runs.push(Run {
                range,
                script,
                font: chosen,
            });
        }
        Ok(runs)
    }

    /// One shaped glyph. Lengths are in ems, so one shaping serves every
    /// size the layout tries. `font: None` is the fallback box.
    struct Glyph {
        font: Option<usize>,
        id: GlyphId,
        /// The byte of the text its cluster starts at.
        cluster: usize,
        advance: f32,
        dx: f32,
        dy: f32,
    }

    /// The fallback box, in ems: its advance, side gap, height and line.
    const BOX: (f32, f32, f32, f32) = (0.7, 0.07, 0.73, 0.07);

    /// A text with its directions (the Unicode bidirectional algorithm;
    /// the first letter decides the paragraph's) and its runs.
    struct Paragraph<'t> {
        text: &'t str,
        bidi: ParagraphBidiInfo<'t>,
        runs: Vec<Run>,
    }

    impl<'t> Paragraph<'t> {
        fn new(text: &'t str) -> Result<Self, String> {
            Ok(Paragraph {
                text,
                bidi: ParagraphBidiInfo::new(text, None),
                runs: runs(text)?,
            })
        }

        fn rtl(&self) -> bool {
            self.bidi.paragraph_level.is_rtl()
        }

        /// The glyphs of one line in the order they stand on it, left to
        /// right.
        fn shape(&self, line: Range<usize>) -> Result<Vec<Glyph>, String> {
            let mut out = Vec::new();
            if line.is_empty() {
                return Ok(out);
            }
            let mut buffer = Buffer::new();
            let (levels, visual) = self.bidi.visual_runs(line);
            for part in visual {
                let rtl = levels[part.start].is_rtl();
                let first = self.runs.partition_point(|r| r.range.end <= part.start);
                let last = self.runs.partition_point(|r| r.range.start < part.end);
                let inside = &self.runs[first..last];
                for k in 0..inside.len() {
                    let run = &inside[if rtl { inside.len() - 1 - k } else { k }];
                    let range = run.range.start.max(part.start)..run.range.end.min(part.end);
                    self.shape_run(run, range, rtl, &mut buffer, &mut out)?;
                }
            }
            Ok(out)
        }

        fn shape_run(
            &self,
            run: &Run,
            range: Range<usize>,
            rtl: bool,
            buffer: &mut Buffer,
            out: &mut Vec<Glyph>,
        ) -> Result<(), String> {
            let Some(n) = run.font else {
                out.push(Glyph {
                    font: None,
                    id: GlyphId::NOTDEF,
                    cluster: range.start,
                    advance: BOX.0,
                    dx: 0.0,
                    dy: 0.0,
                });
                return Ok(());
            };
            let f = font(n)?;
            let em = f32::from(f.units_per_em().max(1));
            buffer.clear();
            buffer.push_str(&self.text[range.clone()]);
            buffer.set_direction(if rtl {
                Direction::RightToLeft
            } else {
                Direction::LeftToRight
            });
            buffer.set_script(Some(run.script));
            harfrust::shape(&ShaperFont::new(f), buffer, ShapeOptions::new())
                .map_err(|e| format!("shaping: {e:?}"))?;
            for (g, p) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                out.push(Glyph {
                    font: run.font,
                    id: GlyphId::new(g.glyph_id),
                    cluster: range.start + g.cluster as usize,
                    advance: p.x_advance as f32 / em,
                    dx: p.x_offset as f32 / em,
                    dy: p.y_offset as f32 / em,
                });
            }
            Ok(())
        }

        /// A line's width in ems.
        fn width(&self, line: Range<usize>) -> Result<f32, String> {
            Ok(self.shape(line)?.iter().map(|g| g.advance).sum())
        }

        /// The text's unbreakable pieces in reading order: where a shaped
        /// cluster and a grapheme cluster both begin.
        fn pieces(&self) -> Result<Vec<Piece>, String> {
            let mut widths: BTreeMap<usize, f32> = BTreeMap::new();
            for g in self.shape(0..self.text.len())? {
                *widths.entry(g.cluster).or_default() += g.advance;
            }
            let mut pieces: Vec<Piece> = Vec::with_capacity(widths.len());
            let mut graphemes = self.text.grapheme_indices(true).peekable();
            for (at, width) in widths {
                while graphemes.next_if(|(i, _)| *i < at).is_some() {}
                match pieces.last_mut() {
                    Some(p) if graphemes.peek().is_none_or(|(i, _)| *i != at) => p.width += width,
                    _ => pieces.push(Piece {
                        at,
                        width,
                        space: graphemes.peek().is_some_and(|(_, g)| *g == " "),
                    }),
                }
            }
            Ok(pieces)
        }

        /// The text in lines (ranges of `pieces`) of at most `limit` ems,
        /// broken at spaces. A word wider than a line is broken between
        /// pieces when `split`; otherwise the answer is `None`.
        fn wrap(
            &self,
            pieces: &[Piece],
            limit: f32,
            split: bool,
        ) -> Result<Option<Vec<Range<usize>>>, String> {
            let mut lines = Vec::new();
            let (mut start, mut i, mut width, mut space) = (0, 0, 0.0, None);
            while i < pieces.len() {
                let p = &pieces[i];
                if p.space {
                    space = Some(i);
                } else if width + p.width > limit {
                    if let Some(s) = space.take() {
                        lines.push(start..s);
                        (start, i, width) = (s + 1, s + 1, 0.0);
                        continue;
                    }
                    if !split {
                        return Ok(None);
                    }
                    if i > start {
                        // Letters can change form at the break: measure the
                        // part as it will be drawn.
                        while i > start + 1
                            && self.width(span(pieces, self.text, start..i))? > limit
                        {
                            i -= 1;
                        }
                        lines.push(start..i);
                        (start, width) = (i, 0.0);
                        continue;
                    }
                }
                width += p.width;
                i += 1;
            }
            if start < pieces.len() {
                lines.push(start..pieces.len());
            }
            Ok(Some(lines))
        }
    }

    struct Piece {
        at: usize,
        /// In ems.
        width: f32,
        space: bool,
    }

    /// The bytes of `text` that a range of its pieces covers.
    fn span(pieces: &[Piece], text: &str, r: Range<usize>) -> Range<usize> {
        let at = |i: usize| pieces.get(i).map_or(text.len(), |p| p.at);
        at(r.start)..at(r.end)
    }

    /// The text a box lays out: at most [`MAX_CLUSTERS`] grapheme clusters
    /// (then `…`) of at most [`MAX_CLUSTER_CHARS`] code points.
    fn bounded(text: &str) -> String {
        let mut out = String::with_capacity(text.len() + '…'.len_utf8());
        for (n, g) in text.graphemes(true).enumerate() {
            if n == MAX_CLUSTERS {
                out.truncate(out.trim_end().len());
                out.push('…');
                break;
            }
            let end = g.char_indices().nth(MAX_CLUSTER_CHARS);
            out.push_str(&g[..end.map_or(g.len(), |(i, _)| i)]);
        }
        out
    }

    /// A text box laid out: its size, the text as shown and its lines.
    pub(super) struct Layout {
        pub(super) size: f32,
        pub(super) text: String,
        pub(super) lines: Vec<Range<usize>>,
    }

    /// The lines of `t` at the largest size from `size` down to `min_size`
    /// that fits; at the smallest, the last line ends in `…`.
    pub(super) fn layout(t: &Text, width: f32) -> Result<Layout, String> {
        let max = t.max_lines as usize;
        let text = bounded(&t.text);
        let para = Paragraph::new(&text)?;
        let pieces = para.pieces()?;
        let mut size = t.size;
        let lines = loop {
            let last_try = size <= t.min_size;
            if let Some(lines) = para.wrap(&pieces, width / size, last_try)?
                && (last_try || lines.len() <= max)
            {
                break lines;
            }
            size = (size - 4.0).max(t.min_size);
        };
        let spans = |lines: &[Range<usize>]| -> Vec<Range<usize>> {
            lines
                .iter()
                .map(|l| span(&pieces, &text, l.clone()))
                .collect()
        };
        if lines.len() <= max {
            let lines = spans(&lines);
            return Ok(Layout { size, text, lines });
        }
        // Too long even at the smallest size: the last line keeps as many
        // whole words as fit before the `…`, or as many pieces of its one
        // word.
        let last = lines[max - 1].clone();
        let words = (last.start + 1..=last.end)
            .rev()
            .filter(|i| pieces.get(*i).is_some_and(|p| p.space));
        let cuts = words.chain((last.start + 1..=last.end).rev());
        let mut kept = spans(&lines[..max - 1]);
        let from = pieces[last.start].at;
        for cut in cuts {
            let end = pieces.get(cut).map_or(text.len(), |p| p.at);
            let shown = format!("{}…", text[..end].trim_end());
            if Paragraph::new(&shown)?.width(from..shown.len())? <= width / size {
                kept.push(from..shown.len());
                return Ok(Layout {
                    size,
                    text: shown,
                    lines: kept,
                });
            }
        }
        let shown = format!("{}…", &text[..from]);
        kept.push(from..shown.len());
        Ok(Layout {
            size,
            text: shown,
            lines: kept,
        })
    }

    /// The outlines of one line in pixels (y down), gathered before
    /// rasterising so that glyphs that touch (Arabic joins, the Devanagari
    /// headline) are filled as one shape, without seams.
    #[derive(Default)]
    struct Outlines {
        path: Vec<PathElement>,
        x: f32,
        y: f32,
        min: (f32, f32),
        max: (f32, f32),
    }

    impl Outlines {
        fn at(&mut self, x: f32, y: f32) -> (f32, f32) {
            let (x, y) = (self.x + x, self.y - y);
            if self.path.is_empty() {
                (self.min, self.max) = ((x, y), (x, y));
            }
            self.min = (self.min.0.min(x), self.min.1.min(y));
            self.max = (self.max.0.max(x), self.max.1.max(y));
            (x, y)
        }

        fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
            self.move_to(x0, y0);
            self.line_to(x1, y0);
            self.line_to(x1, y1);
            self.line_to(x0, y1);
            self.close();
        }
    }

    impl PathSink for Outlines {
        fn move_to(&mut self, x: f32, y: f32) {
            let (x, y) = self.at(x, y);
            self.path.push(PathElement::MoveTo { x, y });
        }
        fn line_to(&mut self, x: f32, y: f32) {
            let (x, y) = self.at(x, y);
            self.path.push(PathElement::LineTo { x, y });
        }
        fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
            let (cx0, cy0) = self.at(cx0, cy0);
            let (x, y) = self.at(x, y);
            self.path.push(PathElement::QuadTo { cx0, cy0, x, y });
        }
        fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
            let (cx0, cy0) = self.at(cx0, cy0);
            let (cx1, cy1) = self.at(cx1, cy1);
            let (x, y) = self.at(x, y);
            self.path.push(PathElement::CurveTo {
                cx0,
                cy0,
                cx1,
                cy1,
                x,
                y,
            });
        }
        fn close(&mut self) {
            self.path.push(PathElement::Close);
        }
    }

    struct Canvas {
        w: usize,
        h: usize,
        px: Vec<u8>,
    }

    impl Canvas {
        fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, c: Rgb) {
            let (x0, y0) = (x as usize, y as usize);
            let x1 = (x0 + w as usize).min(self.w);
            let y1 = (y0 + h as usize).min(self.h);
            for yy in y0.min(self.h)..y1 {
                for xx in x0.min(self.w)..x1 {
                    let i = (yy * self.w + xx) * 3;
                    self.px[i..i + 3].copy_from_slice(&[c.0, c.1, c.2]);
                }
            }
        }

        fn blend(&mut self, x: i64, y: i64, cover: u8, c: Rgb) {
            if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h || cover == 0 {
                return;
            }
            let i = (y as usize * self.w + x as usize) * 3;
            let a = cover as u32;
            for (k, v) in [c.0, c.1, c.2].into_iter().enumerate() {
                let old = self.px[i + k] as u32;
                self.px[i + k] = ((v as u32 * a + old * (255 - a) + 127) / 255) as u8;
            }
        }

        /// Fill a line's outlines.
        fn paint(&mut self, o: &Outlines, c: Rgb) {
            let Some(area) = Area::of(o, self.w, self.h) else {
                return;
            };
            let mut r = Rasterizer::new(area.w, area.h);
            let p = |x: f32, y: f32| point(x - area.left, y - area.top);
            let (mut first, mut pen) = (point(0.0, 0.0), point(0.0, 0.0));
            for e in &o.path {
                match *e {
                    PathElement::MoveTo { x, y } => {
                        first = p(x, y);
                        pen = first;
                    }
                    PathElement::LineTo { x, y } => {
                        area.line(&mut r, pen, p(x, y));
                        pen = p(x, y);
                    }
                    PathElement::QuadTo { cx0, cy0, x, y } => {
                        area.quad(&mut r, pen, p(cx0, cy0), p(x, y));
                        pen = p(x, y);
                    }
                    PathElement::CurveTo {
                        cx0,
                        cy0,
                        cx1,
                        cy1,
                        x,
                        y,
                    } => {
                        area.cubic(&mut r, [pen, p(cx0, cy0), p(cx1, cy1), p(x, y)]);
                        pen = p(x, y);
                    }
                    PathElement::Close => {
                        area.line(&mut r, pen, first);
                        pen = first;
                    }
                }
            }
            r.for_each_pixel_2d(|x, y, a| {
                let cover = (a.min(1.0) * 255.0 + 0.5) as u8;
                self.blend(
                    area.left as i64 + i64::from(x),
                    area.top as i64 + i64::from(y),
                    cover,
                    c,
                );
            });
        }
    }

    /// The part of the canvas a line's outlines are rasterised on, in whole
    /// pixels: their bounds, never more than the canvas and the margin. The
    /// text sets the bounds (stacked marks can be many times the card's
    /// height), so they must not set the allocation.
    struct Area {
        left: f32,
        top: f32,
        w: usize,
        h: usize,
        /// The largest x and y, from the corner, that the rasteriser gets.
        max: Point,
    }

    impl Area {
        /// `None` when nothing of the outlines is on the canvas.
        fn of(o: &Outlines, w: usize, h: usize) -> Option<Area> {
            let (w, h) = (w as f32, h as f32);
            let on = o.max.0 > 0.0 && o.max.1 > 0.0 && o.min.0 < w && o.min.1 < h;
            if o.path.is_empty() || !on {
                return None;
            }
            // A pixel of room on every side: the rasteriser wants every
            // point inside its area.
            let left = (o.min.0.floor() - 1.0).max(-1.0);
            let top = (o.min.1.floor() - 1.0).max(-1.0);
            let max = point(o.max.0.ceil().min(w) - left, o.max.1.ceil().min(h) - top);
            Some(Area {
                left,
                top,
                w: max.x as usize + 2,
                h: max.y as usize + 2,
                max,
            })
        }

        fn holds(&self, p: Point) -> bool {
            (0.0..=self.max.x).contains(&p.x) && (0.0..=self.max.y).contains(&p.y)
        }

        fn clamp(&self, p: Point) -> Point {
            point(p.x.clamp(0.0, self.max.x), p.y.clamp(0.0, self.max.y))
        }

        /// A line, with what lies outside moved to the nearest edge: a
        /// shape cut off at the left still fills the pixels to its right.
        fn line(&self, r: &mut Rasterizer, a: Point, b: Point) {
            if self.holds(a) && self.holds(b) {
                r.draw_line(a, b);
                return;
            }
            // Where the line crosses an edge, as parts of its length. The
            // rest (no crossing, or a line along the edge) sorts to an end.
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let mut cuts = [
                -a.x / dx,
                (self.max.x - a.x) / dx,
                -a.y / dy,
                (self.max.y - a.y) / dy,
                1.0,
            ]
            .map(|t| if t > 0.0 && t < 1.0 { t } else { 1.0 });
            cuts.sort_by(f32::total_cmp);
            let mut from = self.clamp(a);
            for t in cuts {
                let to = if t < 1.0 {
                    point(a.x + dx * t, a.y + dy * t)
                } else {
                    b
                };
                let to = self.clamp(to);
                r.draw_line(from, to);
                from = to;
            }
        }

        fn quad(&self, r: &mut Rasterizer, a: Point, c: Point, b: Point) {
            if [a, c, b].into_iter().all(|p| self.holds(p)) {
                r.draw_quad(a, c, b);
                return;
            }
            let bend = (a.x - 2.0 * c.x + b.x).hypot(a.y - 2.0 * c.y + b.y);
            self.curve(r, bend, a, b, |t| lerp(t, lerp(t, a, c), lerp(t, c, b)));
        }

        fn cubic(&self, r: &mut Rasterizer, [a, c, d, b]: [Point; 4]) {
            if [a, c, d, b].into_iter().all(|p| self.holds(p)) {
                r.draw_cubic(a, c, d, b);
                return;
            }
            let bend =
                |a: Point, c: Point, b: Point| (a.x - 2.0 * c.x + b.x).hypot(a.y - 2.0 * c.y + b.y);
            let most = 3.0 * bend(a, c, d).max(bend(c, d, b));
            self.curve(r, most, a, b, |t| {
                let mid = lerp(t, c, d);
                lerp(t, lerp(t, lerp(t, a, c), mid), lerp(t, mid, lerp(t, d, b)))
            });
        }

        /// A curve that leaves the area, as lines: as many as the
        /// rasteriser itself takes for a curve that bends this much.
        fn curve(
            &self,
            r: &mut Rasterizer,
            bend: f32,
            a: Point,
            b: Point,
            at: impl Fn(f32) -> Point,
        ) {
            let n = 1 + (3.0 * bend * bend).sqrt().sqrt() as usize;
            let mut from = a;
            for i in 1..n {
                let to = at(i as f32 / n as f32);
                self.line(r, from, to);
                from = to;
            }
            self.line(r, from, b);
        }
    }

    fn lerp(t: f32, a: Point, b: Point) -> Point {
        point(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y))
    }

    /// Draw one text box.
    fn text(c: &mut Canvas, t: &Text) -> Result<(), String> {
        // A box never reaches past the card.
        let width = t.width.min(spare(c.w, t.x)) as f32;
        if t.text.is_empty() || width == 0.0 {
            return Ok(());
        }
        let l = layout(t, width)?;
        let para = Paragraph::new(&l.text)?;
        // Lines are as tall as the tallest font in the box needs.
        let mut used = [false; FONTS.len()];
        for r in &para.runs {
            used[r.font.unwrap_or(GENERAL)] = true;
        }
        let (mut ascent, mut descent, mut gap) = (0f32, 0f32, 0f32);
        let mut scalers: [Option<ScalerFont>; FONTS.len()] = [const { None }; FONTS.len()];
        for (n, scaler) in scalers.iter_mut().enumerate().filter(|(n, _)| used[*n]) {
            let s = ScalerFont::unhinted(font(n)?.clone(), Some(l.size));
            if let Some(m) = s.metrics().h_line() {
                ascent = ascent.max(m.ascender);
                descent = descent.max(-m.descender);
                gap = gap.max(m.line_gap);
            }
            *scaler = Some(s);
        }
        for (n, line) in l.lines.iter().enumerate() {
            let glyphs = para.shape(line.clone())?;
            let mut pen = t.x as f32;
            if para.rtl() {
                pen += width - glyphs.iter().map(|g| g.advance).sum::<f32>() * l.size;
            }
            let baseline = (t.y as f32 + ascent + n as f32 * (ascent + descent + gap)).round();
            let mut o = Outlines::default();
            for g in &glyphs {
                o.x = pen + g.dx * l.size;
                o.y = baseline - g.dy * l.size;
                match g.font.and_then(|f| scalers[f].as_ref()) {
                    Some(s) => {
                        if let Some(outline) = s.outline(g.id) {
                            outline
                                .draw(DrawMemory::Scratch, &mut o)
                                .map_err(|e| format!("glyph {}: {e}", g.id))?;
                        }
                    }
                    None => {
                        let (advance, side, height, line) = BOX;
                        let [x0, x1] = [side, advance - side].map(|v| v * l.size);
                        let (y1, b) = (height * l.size, line * l.size);
                        // The inner edge runs the other way round: a hole.
                        o.rect(x0, 0.0, x1, y1);
                        o.rect(x1 - b, b, x0 + b, y1 - b);
                    }
                }
                pen += g.advance * l.size;
            }
            c.paint(&o, t.color);
        }
        Ok(())
    }

    /// The pixels from `x` to the card's edge.
    fn spare(w: usize, x: u32) -> u32 {
        (w as u32).saturating_sub(x)
    }

    /// Draw `spec` as a PNG carrying `hash`.
    pub fn png(spec: &Spec, hash: &str) -> Result<Vec<u8>, String> {
        let c = pixels(spec)?;
        let mut out = Vec::with_capacity(64 * 1024);
        {
            let mut enc = png::Encoder::new(&mut out, spec.width, spec.height);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.add_text_chunk(HASH_KEY.to_string(), hash.to_string())
                .map_err(|e| e.to_string())?;
            let mut wr = enc.write_header().map_err(|e| e.to_string())?;
            wr.write_image_data(&c).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }

    /// Draw `spec`: its pixels, three bytes each.
    pub(super) fn pixels(spec: &Spec) -> Result<Vec<u8>, String> {
        let (w, h) = (spec.width as usize, spec.height as usize);
        let Rgb(r, g, b) = spec.background;
        let mut c = Canvas {
            w,
            h,
            px: [r, g, b].repeat(w * h),
        };
        for r in &spec.rects {
            c.fill(r.x, r.y, r.width, r.height, r.color);
        }
        for t in &spec.texts {
            text(&mut c, t)?;
        }
        Ok(c.px)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn boxed(text: &str, width: u32, size: f32, min_size: f32, max_lines: u32) -> Text {
            Text {
                text: text.into(),
                x: 20,
                y: 10,
                width,
                size,
                min_size,
                max_lines,
                color: Rgb(255, 255, 255),
            }
        }

        fn lines(t: &Text) -> Vec<String> {
            let l = layout(t, t.width as f32).unwrap();
            l.lines.iter().map(|r| l.text[r.clone()].into()).collect()
        }

        fn shaped(s: &str) -> Vec<Glyph> {
            Paragraph::new(s).unwrap().shape(0..s.len()).unwrap()
        }

        fn glyph(n: usize, c: char) -> GlyphId {
            font(n).unwrap().charmap().map_unicode(c).unwrap()
        }

        /// The columns a lone text box draws on, first and last.
        fn inked(t: Text, w: u32, h: u32) -> (usize, usize) {
            let px = pixels(&Spec {
                width: w,
                height: h,
                background: Rgb(0, 0, 0),
                rects: vec![],
                texts: vec![t],
            })
            .unwrap();
            let cols: Vec<usize> = px
                .chunks(3)
                .enumerate()
                .filter(|(_, p)| p[0] > 60)
                .map(|(i, _)| i % w as usize)
                .collect();
            (*cols.iter().min().unwrap(), *cols.iter().max().unwrap())
        }

        #[test]
        fn latin_is_drawn_left_to_right_with_kerning() {
            let g = shaped("Iron, café");
            let want: Vec<GlyphId> = "Iron, café".chars().map(|c| glyph(GENERAL, c)).collect();
            assert_eq!(g.iter().map(|g| g.id).collect::<Vec<_>>(), want);
            let sum = |s: &str| shaped(s).iter().map(|g| g.advance).sum::<f32>();
            assert!(sum("AV") < sum("A") + sum("V"));
            let (first, last) = inked(boxed("Iron", 600, 40.0, 40.0, 1), 640, 80);
            assert!((20..28).contains(&first), "{first}");
            assert!(last < 200, "{last}");
        }

        #[test]
        fn arabic_letters_join_and_start_at_the_right_edge() {
            // Seen, lam-alef (one ligature), meem: last letter first.
            let g = shaped("سلام");
            let alone: Vec<GlyphId> = "سلام".chars().map(|c| glyph(GENERAL, c)).collect();
            assert_eq!(g.len(), 3, "lam and alef are one ligature");
            assert!(g[0].cluster > g[2].cluster);
            assert_ne!(g[2].id, alone[0], "seen takes its initial form");
            let (first, last) = inked(boxed("سلام", 600, 40.0, 40.0, 1), 640, 80);
            assert!(first > 400, "{first}");
            assert!((600..=620).contains(&last), "{last}");
        }

        #[test]
        fn mixed_directions_keep_latin_and_digits_readable() {
            let s = "نسخة Iron 2026 جديدة";
            let g = shaped(s);
            let x = |c: char| {
                let at = s.find(c).unwrap();
                g.iter().position(|g| g.cluster == at).unwrap()
            };
            // Left to right on the line: the last Arabic word, then the
            // Latin and the number in their own order, then the first word.
            assert!(x('ج') < x('I') && x('I') < x('n') && x('n') < x('2') && x('2') < x('6'));
            assert!(x('6') < x('ن'));
            // Digits alone between Arabic words stay left to right too.
            let s = "عام 2026";
            let at: Vec<usize> = shaped(s).iter().map(|g| g.cluster).collect();
            let digits = s.find('2').unwrap();
            assert_eq!(at[..4], [digits, digits + 1, digits + 2, digits + 3]);
            // A bracket in right-to-left text faces the other way.
            assert_eq!(shaped("(س)").last().unwrap().id, glyph(GENERAL, ')'));
        }

        #[test]
        fn hindi_and_bengali_conjuncts_are_one_glyph() {
            for (n, s) in [(DEVANAGARI, "क्ष"), (BENGALI, "ক্ষ")] {
                let g = shaped(s);
                assert_eq!(g.len(), 1, "{s}");
                assert_eq!(g[0].font, Some(n));
                assert!(
                    g[0].id != GlyphId::NOTDEF && g[0].id != glyph(n, s.chars().next().unwrap())
                );
            }
            // The short i is written after its consonant and drawn before.
            let g = shaped("कि");
            assert_ne!(g[0].id, glyph(DEVANAGARI, 'क'));
            assert_eq!(g[1].id, glyph(DEVANAGARI, 'क'));
        }

        #[test]
        fn the_font_follows_the_text() {
            let of = |s: &str| -> Vec<(String, Option<usize>)> {
                let r = runs(s).unwrap();
                r.iter()
                    .map(|r| (s[r.range.clone()].into(), r.font))
                    .collect()
            };
            assert_eq!(of("Iron, 5"), [("Iron, 5".into(), Some(GENERAL))]);
            let mixed = of("Iron लोहा লোহা");
            let order: Vec<_> = mixed.iter().map(|r| r.1).collect();
            let place = |n| order.iter().position(|o| *o == Some(n)).unwrap();
            assert!(place(GENERAL) < place(DEVANAGARI) && place(DEVANAGARI) < place(BENGALI));
            assert!(order.iter().all(Option::is_some));
            // Every character of every script the fonts are there for.
            for (n, range) in [(DEVANAGARI, 0x0904..=0x0939), (BENGALI, 0x0985..=0x0990)] {
                for c in range.filter_map(char::from_u32) {
                    if script(c as u32) != Script::UNKNOWN {
                        assert_eq!(runs(&c.to_string()).unwrap()[0].font, Some(n), "{c}");
                    }
                }
            }
        }

        #[test]
        fn an_unknown_character_is_one_visible_box() {
            for s in ["鉄", "👩🏽\u{200D}🔧"] {
                let g = shaped(s);
                assert_eq!(g.len(), 1, "{s}");
                assert_eq!(g[0].font, None);
                let (first, last) = inked(boxed(s, 600, 40.0, 40.0, 1), 640, 80);
                assert!(first >= 20 && last > first + 15, "{first} {last}");
            }
            let fonts: Vec<_> = shaped("a鉄b").iter().map(|g| g.font).collect();
            assert_eq!(fonts, [Some(GENERAL), None, Some(GENERAL)]);
        }

        #[test]
        fn text_wraps_at_spaces_and_shrinks_before_it_is_cut() {
            let t = boxed("Why wrought iron lasts for centuries", 400, 40.0, 40.0, 4);
            let got = lines(&t);
            assert!(got.len() > 1);
            assert_eq!(got.join(" "), t.text);
            let small = boxed("Why wrought iron lasts for centuries", 400, 40.0, 10.0, 1);
            let l = layout(&small, 400.0).unwrap();
            assert!(l.size < 40.0 && l.lines.len() == 1 && l.text == small.text);
            for s in [
                "लोहे का काम सदियों तक टिकता है",
                "الحديد المطاوع يدوم لقرون طويلة جدا",
            ] {
                let got = lines(&boxed(s, 300, 40.0, 40.0, 4));
                assert!(got.len() > 1, "{got:?}");
                assert_eq!(got.join(" "), s);
            }
        }

        #[test]
        fn shortened_text_ends_in_an_ellipsis_and_fits() {
            for s in [
                "Why wrought iron lasts for centuries in the rain",
                "Donaudampfschifffahrtsgesellschaftskapitän",
                "क्षत्रियक्षत्रियक्षत्रियक्षत्रियक्षत्रियक्षत्रिय",
                "ক্ষত্রিয়ক্ষত্রিয়ক্ষত্রিয়ক্ষত্রিয়ক্ষত্রিয়",
                "سلامسلامسلامسلامسلامسلامسلامسلامسلامسلامسلامسلامسلامسلامسلامسلام",
                "鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄鉄",
            ] {
                let s = &s.repeat(3);
                for max in [1, 2] {
                    let t = boxed(s, 260, 40.0, 36.0, max);
                    let l = layout(&t, 260.0).unwrap();
                    assert_eq!(l.lines.len(), max as usize, "{s}");
                    let cut = l.text.strip_suffix('…').expect(s);
                    assert!(s.starts_with(cut) && !cut.is_empty(), "{cut}");
                    // Never inside a grapheme cluster, on any line.
                    let edges: Vec<usize> = s.grapheme_indices(true).map(|(i, _)| i).collect();
                    assert!(edges.contains(&cut.len()), "{cut}");
                    assert!(l.lines.iter().all(|r| edges.contains(&r.start)));
                    let p = Paragraph::new(&l.text).unwrap();
                    for r in &l.lines {
                        assert!(p.width(r.clone()).unwrap() * l.size <= 260.5, "{s}");
                    }
                }
            }
            // Not even one letter fits beside the ellipsis.
            assert_eq!(lines(&boxed("WWW WWW", 30, 40.0, 40.0, 1)), ["…"]);
            // The longest text a box takes.
            let long = "क्ष ".repeat(400);
            let l = layout(&boxed(long.trim(), 100_000, 10.0, 10.0, 8), 100_000.0).unwrap();
            assert!(l.text.ends_with("क्ष…"));
            assert_eq!(l.text.graphemes(true).count(), MAX_CLUSTERS);
        }

        #[test]
        fn odd_input_still_draws() {
            for s in [
                " ",
                "\u{200D}",
                "\u{202E}abc",
                "\u{0301}",
                "्",
                "\u{1}",
                "a\u{1CF9}",
                "।",
            ] {
                for w in [1, 50, u32::MAX] {
                    let spec = Spec {
                        width: 200,
                        height: 100,
                        background: Rgb(0, 0, 0),
                        rects: vec![],
                        texts: vec![boxed(s, w, 40.0, 8.0, 2)],
                    };
                    pixels(&spec).unwrap();
                }
            }
        }

        /// A line of text as outlines, its pen at `x`, `y`.
        fn outlines(s: &str, size: f32, x: f32, y: f32) -> Outlines {
            let mut o = Outlines::default();
            let mut pen = x;
            for g in shaped(s) {
                let f = ScalerFont::unhinted(font(g.font.unwrap()).unwrap().clone(), Some(size));
                (o.x, o.y) = (pen + g.dx * size, y - g.dy * size);
                if let Some(outline) = f.outline(g.id) {
                    outline.draw(DrawMemory::Scratch, &mut o).unwrap();
                }
                pen += g.advance * size;
            }
            o
        }

        fn painted(o: &Outlines, w: usize, h: usize) -> Vec<u8> {
            let px = vec![0; w * h * 3];
            let mut c = Canvas { w, h, px };
            c.paint(o, Rgb(255, 255, 255));
            c.px
        }

        #[test]
        fn text_cut_off_by_the_card_is_drawn_as_the_part_that_shows() {
            // Each side, two corners, and every side at once. The whole
            // text is drawn on a canvas with room for it.
            const ROOM: usize = 400;
            for (x, y) in [
                (-60.0, 90.0),
                (70.0, 90.0),
                (10.3, 30.0),
                (10.3, 130.0),
                (-60.5, 25.5),
                (80.0, 140.0),
                (-150.0, 160.0),
            ] {
                for (s, size) in [("Sg&8", 90.0), ("سلام", 90.0), ("क्षि", 90.0), ("S8", 240.0)]
                {
                    let (w, h) = (120, 100);
                    let got = painted(&outlines(s, size, x, y), w, h);
                    let room = ROOM as f32;
                    let (bw, bh) = (w + 3 * ROOM, h + 2 * ROOM);
                    let whole = painted(&outlines(s, size, x + room, y + room), bw, bh);
                    for (i, p) in got.iter().step_by(3).enumerate() {
                        let at = ((i / w + ROOM) * bw + i % w + ROOM) * 3;
                        let off = p.abs_diff(whole[at]);
                        assert!(off <= 4, "{s} at {x},{y}: pixel {i} is off by {off}");
                    }
                }
            }
        }

        #[test]
        fn the_raster_area_never_outgrows_the_card() {
            // Nothing to draw, so nothing to allocate.
            for (x, y) in [(-900.0, 50.0), (900.0, 50.0), (9.0, -500.0), (9.0, 900.0)] {
                assert!(Area::of(&outlines("Iron", 40.0, x, y), 200, 100).is_none());
            }
            assert!(Area::of(&Outlines::default(), 200, 100).is_none());
            let mut far = Outlines::default();
            far.rect(-1e9, -1e9, 1e9, 1e9);
            let a = Area::of(&far, 200, 100).unwrap();
            assert!(a.w <= 203 && a.h <= 103, "{} x {}", a.w, a.h);
            assert!(painted(&far, 200, 100).iter().all(|v| *v == 255));
        }

        #[test]
        fn a_cluster_keeps_a_fixed_number_of_marks() {
            let marks = "\u{0301}".repeat(1999);
            let l = layout(&boxed(&format!("a{marks}"), 600, 400.0, 400.0, 1), 600.0).unwrap();
            assert_eq!(l.text.chars().count(), MAX_CLUSTER_CHARS);
            // The text after the cluster is still there.
            let l = layout(&boxed(&format!("a{marks}b"), 600, 40.0, 40.0, 1), 600.0).unwrap();
            assert!(l.text.ends_with("\u{0301}b"));
            let family = "👩🏽\u{200D}👩🏽\u{200D}👧🏽\u{200D}👦🏽";
            assert_eq!(bounded(family), family);
        }

        /// `CARD_SAMPLES=<folder> cargo test -p engine-core --features
        /// publish card_samples -- --ignored` writes cards to look at.
        #[test]
        #[ignore = "writes sample cards for a person to look at"]
        fn card_samples() {
            let dir = PathBuf::from(std::env::var("CARD_SAMPLES").unwrap());
            for (name, title, site) in [
                (
                    "latin",
                    "Why wrought iron lasts: AV, café, Ελλάδα, Кузница",
                    "The Yard",
                ),
                (
                    "arabic",
                    "الحديد المطاوع: لماذا يدوم لقرون؟",
                    "ساحة الحدادة",
                ),
                (
                    "mixed",
                    "دليل Hammerwright 0.1 (إصدار 2026) للحدادين: 15% خصم",
                    "The Yard",
                ),
                (
                    "hindi",
                    "क्षत्रिय और लोहार: पिटवाँ लोहा सदियों तक क्यों टिकता है? श्री विद्यार्थी 2026।",
                    "लोहार की कार्यशाला",
                ),
                (
                    "bengali",
                    "পেটা লোহা কেন শতাব্দী ধরে টিকে থাকে? ক্ষুদ্র শিল্প ও স্বাস্থ্য ২০২৬",
                    "কামারের কর্মশালা",
                ),
                (
                    "long",
                    "Why wrought iron lasts: a very long title that has to wrap over several lines on the card, shrink to its smallest size and then still be cut because it never ends",
                    "Donaudampfschifffahrtsgesellschaftskapitänsmützenfabrik",
                ),
                (
                    "arabic-long",
                    "الحديد المطاوع مادة قديمة استخدمها الحدادون منذ قرون في صناعة الأبواب والنوافذ والأسوار والجسور وما زالت تستخدم حتى اليوم في أعمال الترميم والبناء والزخرفة في كل مكان",
                    "The Yard",
                ),
                ("unknown", "Iron 鉄 and 👩🏽\u{200D}🔧 tools", "鉄の庭"),
            ] {
                let mut spec = super::super::tests::spec(title);
                spec.texts[1].text = site.into();
                std::fs::write(dir.join(format!("{name}.png")), png(&spec, "0").unwrap()).unwrap();
            }
        }
    }
}

/// Draw a card (with the `cards` feature, which `publish` brings).
#[cfg(feature = "cards")]
pub fn draw(req: &Request) -> anyhow::Result<Vec<u8>> {
    draw::png(&req.spec, &req.hash)
        .map_err(|e| anyhow::anyhow!("drawing {}: {e}", req.rel.display()))
}

/// Without the `cards` feature no card is drawn.
#[cfg(not(feature = "cards"))]
pub fn draw(req: &Request) -> anyhow::Result<Vec<u8>> {
    anyhow::bail!(
        "{}: this build has no social cards (the `publish` feature draws them)",
        req.rel.display()
    )
}

/// Whether this build draws cards.
pub fn available() -> bool {
    cfg!(feature = "cards")
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn spec(title: &str) -> Spec {
        let t = Template::parse(include_str!("../builtin/cards/default.toml")).unwrap();
        t.resolve(|s| {
            Ok(s.replace("{{ title }}", title)
                .replace("{{ site.name }}", "The Yard")
                .replace("{{ background }}", "#1d2433")
                .replace("{{ foreground }}", "#ffffff")
                .replace("{{ accent }}", "#e8a33d"))
        })
        .unwrap()
    }

    #[test]
    fn locations_and_colours() {
        assert_eq!(
            location("/articles/hello/").unwrap().0,
            "/_engine/cards/articles/hello.png"
        );
        assert_eq!(location("/").unwrap().0, "/_engine/cards/index.png");
        assert!(location("/feed.xml").is_none());
        assert_eq!(Rgb::parse("#fa0").unwrap(), Rgb(255, 170, 0));
        assert!(Rgb::parse("red").is_err());
        assert!(Template::parse("background = '#000'\nwidth = 10").is_err());
    }

    #[test]
    fn collect_keeps_cards_for_the_render_only() {
        let s = spec("Hello");
        let req = Request {
            rel: "_engine/cards/a.png".into(),
            hash: s.hash(),
            spec: s,
        };
        record(req.clone());
        let ((), got) = collect(|| {
            record(req.clone());
            record(req.clone());
        });
        assert_eq!(got.len(), 1);
        let ((), none) = collect(|| {});
        assert!(none.is_empty());
    }

    #[cfg(feature = "cards")]
    #[test]
    fn a_card_is_drawn_with_its_hash() {
        let s = spec(
            "Why wrought iron lasts: a very long title that has to wrap over several lines on the card and still fit",
        );
        let hash = s.hash();
        assert_ne!(hash, spec("Other").hash());
        let req = Request {
            rel: "_engine/cards/x.png".into(),
            hash: hash.clone(),
            spec: s,
        };
        let png = draw(&req).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(hash_in(&png[..HEAD_BYTES.min(png.len())]), Some(hash));
        assert!(png.len() < 400 * 1024, "{} bytes", png.len());
    }
}
