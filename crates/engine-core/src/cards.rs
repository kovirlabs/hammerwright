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
//!   from a bundled font (DejaVu Sans Bold) rasterised by `fontdue`, the
//!   image encoded by the `png` crate (both pure Rust). The light choice:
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
const DRAWING_VERSION: &str = "1";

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
                .take(300)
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
    use std::sync::OnceLock;

    // The only font cards ever parse: built into the binary. No card
    // setting, template, content or upload can name another font file;
    // keep it so (RUSTSEC-2026-0192: ttf-parser, under fontdue, is
    // unmaintained, and is accepted only because its input is this file).
    static FONT_GZ: &[u8] = include_bytes!("../fonts/DejaVuSans-Bold.ttf.gz");

    fn font() -> Result<&'static fontdue::Font, String> {
        static FONT: OnceLock<Result<fontdue::Font, String>> = OnceLock::new();
        FONT.get_or_init(|| {
            use std::io::Read;
            let mut ttf = Vec::with_capacity(720 * 1024);
            flate2::read::GzDecoder::new(FONT_GZ)
                .read_to_end(&mut ttf)
                .map_err(|e| format!("the card font: {e}"))?;
            fontdue::Font::from_bytes(ttf, fontdue::FontSettings::default())
                .map_err(|e| format!("the card font: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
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
    }

    fn width_of(f: &fontdue::Font, s: &str, size: f32) -> f32 {
        let mut w = 0.0;
        let mut prev = None;
        for ch in s.chars() {
            if let Some(p) = prev {
                w += f.horizontal_kern(p, ch, size).unwrap_or(0.0);
            }
            w += f.metrics(ch, size).advance_width;
            prev = Some(ch);
        }
        w
    }

    /// Words in lines of at most `width` pixels; `None` if they need more
    /// than `max` lines. A single word wider than the box is cut.
    fn wrap(
        f: &fontdue::Font,
        text: &str,
        size: f32,
        width: f32,
        max: usize,
    ) -> Option<Vec<String>> {
        let mut lines: Vec<String> = Vec::new();
        let mut cur = String::new();
        for word in text.split(' ') {
            let trial = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if width_of(f, &trial, size) <= width || cur.is_empty() {
                cur = trial;
            } else {
                lines.push(std::mem::take(&mut cur));
                cur = word.to_string();
            }
            if lines.len() > max {
                return None;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        (lines.len() <= max).then_some(lines)
    }

    /// The lines of `t` at the largest size from `size` down to `min_size`
    /// that fits; at the smallest, the last line ends in `…`.
    fn layout(f: &fontdue::Font, t: &Text) -> (f32, Vec<String>) {
        let (width, max) = (t.width as f32, t.max_lines as usize);
        let mut size = t.size;
        loop {
            if let Some(lines) = wrap(f, &t.text, size, width, max) {
                return (size, lines);
            }
            if size <= t.min_size {
                break;
            }
            size = (size - 4.0).max(t.min_size);
        }
        // Too long even at the smallest size: as many words as fit.
        let mut words: Vec<&str> = t.text.split(' ').collect();
        while !words.is_empty() {
            words.pop();
            let s = format!("{}…", words.join(" "));
            if let Some(lines) = wrap(f, &s, size, width, max) {
                return (size, lines);
            }
        }
        (size, vec!["…".into()])
    }

    /// Draw `spec` as a PNG carrying `hash`.
    pub fn png(spec: &Spec, hash: &str) -> Result<Vec<u8>, String> {
        let f = font()?;
        let (w, h) = (spec.width as usize, spec.height as usize);
        let mut c = Canvas {
            w,
            h,
            px: Vec::with_capacity(w * h * 3),
        };
        for _ in 0..w * h {
            c.px.extend_from_slice(&[spec.background.0, spec.background.1, spec.background.2]);
        }
        for r in &spec.rects {
            c.fill(r.x, r.y, r.width, r.height, r.color);
        }
        for t in &spec.texts {
            if t.text.is_empty() {
                continue;
            }
            let (size, lines) = layout(f, t);
            let lm = f.horizontal_line_metrics(size);
            let ascent = lm.map_or(size * 0.8, |m| m.ascent);
            let line_h = lm.map_or(size * 1.2, |m| m.new_line_size);
            for (n, line) in lines.iter().enumerate() {
                let baseline = t.y as f32 + ascent + n as f32 * line_h;
                let mut pen = t.x as f32;
                let mut prev = None;
                for ch in line.chars() {
                    if let Some(p) = prev {
                        pen += f.horizontal_kern(p, ch, size).unwrap_or(0.0);
                    }
                    let (m, bitmap) = f.rasterize(ch, size);
                    let left = (pen + m.xmin as f32).round() as i64;
                    let top = (baseline - m.height as f32 - m.ymin as f32).round() as i64;
                    for gy in 0..m.height {
                        for gx in 0..m.width {
                            c.blend(
                                left + gx as i64,
                                top + gy as i64,
                                bitmap[gy * m.width + gx],
                                t.color,
                            );
                        }
                    }
                    pen += m.advance_width;
                    prev = Some(ch);
                }
            }
        }
        let mut out = Vec::with_capacity(64 * 1024);
        {
            let mut enc = png::Encoder::new(&mut out, spec.width, spec.height);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.add_text_chunk(HASH_KEY.to_string(), hash.to_string())
                .map_err(|e| e.to_string())?;
            let mut wr = enc.write_header().map_err(|e| e.to_string())?;
            wr.write_image_data(&c.px).map_err(|e| e.to_string())?;
        }
        Ok(out)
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

    fn spec(title: &str) -> Spec {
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
