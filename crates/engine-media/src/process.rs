//! Decoding, metadata stripping and resizing (CPU work: call it through
//! `engine_core::background::run`).

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};

use crate::MediaConfig;
use crate::sniff::Kind;

/// A file ready to store.
#[derive(Debug)]
pub struct Processed {
    pub kind: Kind,
    /// The bytes to keep as "the original" (re-encoded for JPEG, PNG and
    /// WebP: no metadata left).
    pub original: Vec<u8>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Resized copies, smallest first.
    pub variants: Vec<(u32, Vec<u8>)>,
}

/// Why processing failed (shown to the uploader).
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error("the image is {w}×{h} pixels; the limit is {max} million pixels")]
    TooManyPixels { w: u32, h: u32, max: u64 },
    #[error("the file could not be read as {0}: {1}")]
    Broken(&'static str, String),
}

fn format_of(kind: Kind) -> Option<ImageFormat> {
    match kind {
        Kind::Jpeg => Some(ImageFormat::Jpeg),
        Kind::Png => Some(ImageFormat::Png),
        Kind::Gif => Some(ImageFormat::Gif),
        Kind::Webp => Some(ImageFormat::WebP),
        Kind::Pdf => None,
    }
}

fn encode(img: &DynamicImage, kind: Kind, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match kind {
        Kind::Jpeg => {
            // JPEG has no alpha channel.
            let rgb = img.to_rgb8();
            JpegEncoder::new_with_quality(&mut out, quality)
                .encode_image(&rgb)
                .map_err(|e| e.to_string())?;
        }
        Kind::Webp => {
            // The `image` crate writes lossless WebP.
            let rgba = img.to_rgba8();
            WebPEncoder::new_lossless(&mut out)
                .encode(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| e.to_string())?;
        }
        // GIF variants and PNG are written as PNG (lossless).
        Kind::Png | Kind::Gif => {
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
                .map_err(|e| e.to_string())?;
        }
        Kind::Pdf => unreachable!("PDFs are not images"),
    }
    Ok(out)
}

/// The file type of a variant of `kind` (GIF variants are PNG).
pub fn variant_kind(kind: Kind) -> Kind {
    if kind == Kind::Gif { Kind::Png } else { kind }
}

/// An aspect ratio a template asks for, in lowest terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ratio {
    w: u32,
    h: u32,
}

impl Ratio {
    /// `16:9` or `16/9`; both parts 1 to 100.
    pub fn parse(s: &str) -> Option<Ratio> {
        let (w, h) = s.split_once([':', '/'])?;
        let part = |p: &str| p.trim().parse().ok().filter(|n| (1..=100u32).contains(n));
        let (w, h) = (part(w)?, part(h)?);
        let (mut a, mut b) = (w, h);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        Some(Ratio { w: w / a, h: h / a })
    }
}

impl std::fmt::Display for Ratio {
    /// As in file names: `16x9`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.w, self.h)
    }
}

/// What a copy is cut and scaled to: `media(id, ratio=...)`, or one of the
/// site's named renditions (`[media.renditions]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shape {
    /// None: the whole picture.
    pub ratio: Option<Ratio>,
    /// The widest copy; none: the widest of `[media] widths`.
    pub width: Option<u32>,
}

impl Shape {
    /// As in file names: `16x9`, or `full`.
    pub fn ratio_name(&self) -> String {
        self.ratio.map_or("full".into(), |r| r.to_string())
    }

    /// The copies' widths when the cut is `w` pixels wide, smallest first:
    /// never wider than the cut.
    fn widths(&self, w: u32, cfg: &MediaConfig) -> Vec<u32> {
        let most = self.width.or(cfg.widths.iter().copied().max());
        let most = most.map_or(w, |m| m.min(w));
        let mut all: Vec<u32> = cfg.widths.iter().copied().filter(|x| *x < most).collect();
        all.push(most);
        all.sort_unstable();
        all.dedup();
        all
    }

    /// The hash the copies are cached and named by: of the file's contents
    /// (`sha256`) and of everything that shapes them. The same inputs give
    /// the same copies, so a name never changes its contents.
    pub fn key(&self, sha256: &str, focal: &str, cfg: &MediaConfig) -> String {
        // The whole picture doesn't depend on the focal point.
        let focal = if self.ratio.is_some() { focal } else { "" };
        let text = format!(
            "1/{sha256}/{}/{focal}/{:?}/{:?}/{}",
            self.ratio_name(),
            self.width,
            cfg.widths,
            cfg.jpeg_quality
        );
        let hash = Sha256::digest(text.as_bytes());
        hash[..6].iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl From<Ratio> for Shape {
    fn from(r: Ratio) -> Shape {
        Shape {
            ratio: Some(r),
            width: None,
        }
    }
}

/// A focal point as text: percent from the left and the top, `050033`.
pub fn focal_key(focal: Option<(f64, f64)>) -> String {
    let (x, y) = focal.unwrap_or((0.5, 0.5));
    let p = |v: f64| (v.clamp(0.0, 1.0) * 100.0).round() as u32;
    format!("{:03}{:03}", p(x), p(y))
}

/// The largest part of a `w`×`h` image in `ratio`, as near to centred on the
/// focal point as the edges allow: `(x, y, width, height)`.
pub fn crop_rect(
    (w, h): (u32, u32),
    ratio: Ratio,
    focal: Option<(f64, f64)>,
) -> (u32, u32, u32, u32) {
    let (fx, fy) = focal.unwrap_or((0.5, 0.5));
    // `a * n / d`, rounded, at least one pixel and at most `max`.
    let scale = |a: u32, n: u32, d: u32, max: u32| {
        let v = (u64::from(a) * u64::from(n) + u64::from(d) / 2) / u64::from(d);
        v.clamp(1, u64::from(max)) as u32
    };
    let (cw, ch) = if u64::from(w) * u64::from(ratio.h) > u64::from(h) * u64::from(ratio.w) {
        (scale(h, ratio.w, ratio.h, w), h)
    } else {
        (w, scale(w, ratio.h, ratio.w, h))
    };
    let start = |f: f64, size: u32, cut: u32| {
        let at = f * f64::from(size) - f64::from(cut) / 2.0;
        at.round().clamp(0.0, f64::from(size - cut)) as u32
    };
    (start(fx, w, cw), start(fy, h, ch), cw, ch)
}

/// One cropped copy.
#[derive(Debug)]
pub struct Cropped {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// Copies of a stored image (`bytes`, already clean) in `shape`, cut around
/// `focal`: one for each of `widths` below the shape's own, and that one.
/// Never enlarged.
pub fn crop(
    bytes: &[u8],
    kind: Kind,
    shape: Shape,
    focal: Option<(f64, f64)>,
    cfg: &MediaConfig,
) -> Result<Vec<Cropped>, ProcessError> {
    let broken = |e: String| ProcessError::Broken(kind.mime(), e);
    let format = format_of(kind).ok_or_else(|| broken("not an image".into()))?;
    let img =
        image::load_from_memory_with_format(bytes, format).map_err(|e| broken(e.to_string()))?;
    let part = match shape.ratio {
        Some(r) => {
            let (x, y, w, h) = crop_rect((img.width(), img.height()), r, focal);
            img.crop_imm(x, y, w, h)
        }
        None => img,
    };
    let (w, h) = (part.width(), part.height());
    let vk = variant_kind(kind);
    let mut out = Vec::new();
    for cw in shape.widths(w, cfg) {
        let ch = ((u64::from(h) * u64::from(cw)) / u64::from(w)).max(1) as u32;
        let data = if cw == w {
            encode(&part, vk, cfg.jpeg_quality)
        } else {
            encode(
                &part.resize_exact(cw, ch, FilterType::Lanczos3),
                vk,
                cfg.jpeg_quality,
            )
        };
        out.push(Cropped {
            width: cw,
            height: if cw == w { h } else { ch },
            bytes: data.map_err(broken)?,
        });
    }
    Ok(out)
}

/// Validate and prepare an upload whose type was sniffed as `kind`.
pub fn process(bytes: &[u8], kind: Kind, cfg: &MediaConfig) -> Result<Processed, ProcessError> {
    let Some(format) = format_of(kind) else {
        return Ok(Processed {
            kind,
            original: bytes.to_vec(),
            width: None,
            height: None,
            variants: Vec::new(),
        });
    };
    let name = kind.mime();
    let max_pixels = cfg.max_megapixels * 1_000_000;
    // Read the size from the header first, so a decompression bomb is
    // refused before any pixel memory is allocated.
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    limits.max_alloc = Some(max_pixels.saturating_mul(8).max(64 * 1024 * 1024));
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| ProcessError::Broken(name, e.to_string()))?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > max_pixels {
        return Err(ProcessError::TooManyPixels {
            w,
            h,
            max: cfg.max_megapixels,
        });
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)
        .map_err(|e| ProcessError::Broken(name, e.to_string()))?;
    img.apply_orientation(orientation);
    let (w, h) = (img.width(), img.height());
    let original = if kind == Kind::Gif {
        // Keep GIFs as uploaded (animation); GIF has no EXIF block.
        bytes.to_vec()
    } else {
        encode(&img, kind, cfg.jpeg_quality).map_err(|e| ProcessError::Broken(name, e))?
    };
    let mut widths: Vec<u32> = cfg.widths.iter().copied().filter(|x| *x < w).collect();
    widths.sort_unstable();
    widths.dedup();
    let vk = variant_kind(kind);
    let mut variants = Vec::new();
    for vw in widths {
        let vh = ((u64::from(h) * u64::from(vw)) / u64::from(w)).max(1) as u32;
        let small = img.resize_exact(vw, vh, FilterType::Lanczos3);
        let data =
            encode(&small, vk, cfg.jpeg_quality).map_err(|e| ProcessError::Broken(name, e))?;
        variants.push((vw, data));
    }
    Ok(Processed {
        kind,
        original,
        width: Some(w),
        height: Some(h),
        variants,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A JPEG with an EXIF block carrying a fake GPS marker.
    pub fn jpeg_with_exif(w: u32, h: u32) -> Vec<u8> {
        let img = DynamicImage::new_rgb8(w, h);
        let mut plain = Vec::new();
        JpegEncoder::new_with_quality(&mut plain, 90)
            .encode_image(&img.to_rgb8())
            .unwrap();
        // Insert an APP1 "Exif" segment after SOI.
        let payload = b"Exif\0\0GPS-SECRET-LOCATION";
        let len = (payload.len() + 2) as u16;
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(payload);
        out.extend_from_slice(&plain[2..]);
        out
    }

    #[test]
    fn jpeg_metadata_is_dropped_and_variants_made() {
        let cfg = MediaConfig::default();
        let bytes = jpeg_with_exif(1000, 500);
        assert!(bytes.windows(10).any(|w| w == b"GPS-SECRET"));
        let p = process(&bytes, Kind::Jpeg, &cfg).unwrap();
        assert_eq!((p.width, p.height), (Some(1000), Some(500)));
        assert!(!p.original.windows(10).any(|w| w == b"GPS-SECRET"));
        let widths: Vec<u32> = p.variants.iter().map(|v| v.0).collect();
        assert_eq!(widths, [320, 640, 960]);
        let small = image::load_from_memory(&p.variants[0].1).unwrap();
        assert_eq!((small.width(), small.height()), (320, 160));
    }

    #[test]
    fn ratios() {
        let r = |s: &str| Ratio::parse(s).map(|r| r.to_string());
        assert_eq!(r("16:9").as_deref(), Some("16x9"));
        assert_eq!(r("32 / 18").as_deref(), Some("16x9"));
        assert_eq!(r("1:1").as_deref(), Some("1x1"));
        for bad in [
            "", "16", "0:1", "16:0", "101:1", "-1:2", "1.5:1", "a:b", "1:2:3",
        ] {
            assert_eq!(r(bad), None, "{bad}");
        }
    }

    #[test]
    fn crops_keep_the_focal_point_in_view() {
        let r = |s: &str| Ratio::parse(s).unwrap();
        let wide = (1000, 500);
        // The centre without a focal point.
        assert_eq!(crop_rect(wide, r("1:1"), None), (250, 0, 500, 500));
        assert_eq!(crop_rect(wide, r("4:1"), None), (0, 125, 1000, 250));
        // Around the point, stopped by the edges.
        assert_eq!(
            crop_rect(wide, r("1:1"), Some((0.6, 0.1))),
            (350, 0, 500, 500)
        );
        assert_eq!(
            crop_rect(wide, r("1:1"), Some((0.0, 0.5))),
            (0, 0, 500, 500)
        );
        assert_eq!(
            crop_rect(wide, r("1:1"), Some((1.0, 0.5))),
            (500, 0, 500, 500)
        );
        assert_eq!(
            crop_rect((500, 1000), r("1:1"), Some((0.5, 0.9))),
            (0, 500, 500, 500)
        );
        // Its own ratio is the whole image; extremes never leave it.
        assert_eq!(
            crop_rect(wide, r("2:1"), Some((0.9, 0.9))),
            (0, 0, 1000, 500)
        );
        assert_eq!(
            crop_rect((3, 1000), r("100:1"), Some((1.0, 1.0))),
            (0, 999, 3, 1)
        );
        for f in [0.0, 0.13, 0.5, 0.77, 1.0] {
            for ratio in ["16:9", "9:16", "3:2", "100:1", "1:100"] {
                let (x, y, w, h) = crop_rect((641, 427), r(ratio), Some((f, 1.0 - f)));
                assert!(
                    x + w <= 641 && y + h <= 427 && w > 0 && h > 0,
                    "{ratio} {f}"
                );
                let (px, py) = (f * 641.0, (1.0 - f) * 427.0);
                assert!(f64::from(x) <= px + 1.0 && px <= f64::from(x + w) + 1.0);
                assert!(f64::from(y) <= py + 1.0 && py <= f64::from(y + h) + 1.0);
            }
        }
        assert_eq!(focal_key(None), "050050");
        assert_eq!(focal_key(Some((0.29, 1.0))), "029100");
    }

    #[test]
    fn a_crop_shows_the_right_part_and_is_never_enlarged() {
        // Red on the left half, blue on the right.
        let img = image::RgbImage::from_fn(1000, 500, |x, _| {
            image::Rgb(if x < 500 { [255, 0, 0] } else { [0, 0, 255] })
        });
        let mut png = Vec::new();
        DynamicImage::from(img)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let cfg = MediaConfig::default();
        let ratio = Ratio::parse("1:1").unwrap();
        for (focal, want) in [((0.1, 0.5), [255, 0, 0]), ((0.9, 0.5), [0, 0, 255])] {
            let made = crop(&png, Kind::Png, ratio.into(), Some(focal), &cfg).unwrap();
            let sizes: Vec<_> = made.iter().map(|c| (c.width, c.height)).collect();
            assert_eq!(sizes, [(320, 320), (500, 500)]);
            for c in &made {
                let got = image::load_from_memory(&c.bytes).unwrap().to_rgb8();
                assert_eq!((got.width(), got.height()), (c.width, c.height));
                assert_eq!(got.get_pixel(c.width / 2, c.height / 2).0, want);
            }
        }
    }

    #[test]
    fn pixel_bombs_are_refused_before_decoding() {
        let cfg = MediaConfig {
            max_megapixels: 1,
            ..Default::default()
        };
        let img = DynamicImage::new_rgb8(2000, 1000);
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let err = process(&png, Kind::Png, &cfg).unwrap_err();
        assert!(matches!(err, ProcessError::TooManyPixels { .. }), "{err}");
    }

    #[test]
    fn broken_images_are_refused() {
        let cfg = MediaConfig::default();
        let err = process(b"\x89PNG\r\n\x1a\ngarbage", Kind::Png, &cfg).unwrap_err();
        assert!(matches!(err, ProcessError::Broken(..)), "{err}");
    }
}
