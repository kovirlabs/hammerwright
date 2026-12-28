//! The `media()` template function.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use engine_core::builder::SiteExtension;
use engine_core::tags::{self, CacheTag};
use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind, State};
use serde::Serialize;

use crate::process::{Ratio, Shape};
use crate::store::Crop;
use crate::{Media, MediaStore};

/// What templates get from `media(id)`.
#[derive(Debug, Serialize)]
pub struct ImageData {
    pub id: i64,
    pub url: String,
    pub srcset: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub alt: String,
    pub title: String,
    pub caption: String,
    pub credit: String,
    pub mime: String,
    pub is_image: bool,
    pub name: String,
    /// `[{width, url}]`, smallest first.
    pub variants: Vec<serde_json::Value>,
}

impl ImageData {
    /// `None` for private and withdrawn files.
    pub fn of(m: &Media) -> Option<ImageData> {
        Some(ImageData {
            id: m.id,
            url: m.url()?,
            srcset: m.srcset(),
            width: m.width,
            height: m.height,
            alt: m.alt.clone(),
            title: m.title.clone(),
            caption: m.caption.clone(),
            credit: m.credit.clone(),
            mime: m.mime.clone(),
            is_image: m.is_image(),
            name: m.file_name(),
            variants: m
                .variants
                .iter()
                .filter_map(|w| Some(serde_json::json!({ "width": w, "url": m.variant_url(*w)? })))
                .collect(),
        })
    }

    /// The same file, shown as its copies in one shape.
    pub fn cropped(mut self, m: &Media, c: &Crop) -> ImageData {
        let url = |w: u32| {
            let file = m.crop_file(&c.ratio, &c.key, w);
            format!("/media/{}/{file}", m.id)
        };
        let Some(&(w, h)) = c.sizes.last() else {
            return self;
        };
        self.url = url(w);
        self.width = Some(w as i32);
        self.height = Some(h as i32);
        let set: Vec<String> = c
            .sizes
            .iter()
            .map(|(w, _)| format!("{} {w}w", url(*w)))
            .collect();
        self.srcset = Some(set.join(", "));
        self.variants = c.sizes[..c.sizes.len() - 1]
            .iter()
            .map(|(w, _)| serde_json::json!({ "width": w, "url": url(*w) }))
            .collect();
        self
    }
}

/// Files by number and shape.
type Memo = HashMap<(i64, Option<Shape>), Value>;

/// Adds `media(id)` to templates: the public file with its `srcset`, or
/// none (missing, private or withdrawn). `media(id, ratio="16:9")` gives its
/// copies cropped to that shape around the file's focal point, and
/// `media(id, rendition="card")` those of a rendition of the site
/// (`[media.renditions]`). Pages record the tag `i:media:<id>`, so a
/// changed description or a deleted file re-renders them.
#[derive(Clone)]
pub struct MediaExtension {
    store: MediaStore,
    rt: tokio::runtime::Handle,
    /// During a whole-site render: each file looked up once.
    memo: Arc<Mutex<Option<Memo>>>,
}

impl MediaExtension {
    pub fn new(store: MediaStore, rt: tokio::runtime::Handle) -> Self {
        MediaExtension {
            store,
            rt,
            memo: Arc::default(),
        }
    }

    /// [`MediaExtension::lookup`] once per render: `jsonld(page)` in the
    /// `<head>` and the page's own `media()` ask for the same file, and a
    /// page rendered per request would otherwise query it twice. Kept in
    /// the render's temporaries; the cache tag is recorded on every call.
    fn lookup_once(&self, state: &State, id: &Value, shape: Option<Shape>) -> Result<Value, Error> {
        if id.is_undefined() || id.is_none() {
            return Ok(Value::from(()));
        }
        let memo = format!("\0media\0{id:?}\0{shape:?}");
        if let Some(v) = state.get_temp(&memo) {
            if let Some(n) = i64::try_from(id.clone())
                .ok()
                .or_else(|| id.as_str().and_then(|s| s.trim().parse().ok()))
            {
                tags::record(CacheTag::item("media", n.to_string()));
            }
            return Ok(v);
        }
        let v = self.lookup(id, shape)?;
        state.set_temp(&memo, v.clone());
        Ok(v)
    }

    fn lookup(&self, id: &Value, shape: Option<Shape>) -> Result<Value, Error> {
        if id.is_undefined() || id.is_none() {
            return Ok(Value::from(()));
        }
        let id: i64 = match i64::try_from(id.clone()) {
            Ok(i) => i,
            Err(_) => match id.as_str().and_then(|s| s.trim().parse().ok()) {
                Some(i) => i,
                None => {
                    return Err(Error::new(
                        ErrorKind::InvalidOperation,
                        "media(id): id must be a number",
                    ));
                }
            },
        };
        tags::record(CacheTag::item("media", id.to_string()));
        let key = (id, shape);
        if let Some(v) = self
            .memo
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|m| m.get(&key))
        {
            return Ok(v.clone());
        }
        let m = self
            .rt
            .block_on(self.store.get(id))
            .map_err(|e| engine_core::templates::fn_error_in(&format!("media({id})"), e))?;
        let v = match m.as_ref().and_then(|m| Some((m, ImageData::of(m)?))) {
            Some((m, d)) => {
                let crop = match shape {
                    Some(r) => self.rt.block_on(self.store.crop(m, r)),
                    None => Ok(None),
                };
                Value::from_serialize(match crop {
                    Ok(Some(c)) => d.cropped(m, &c),
                    Ok(None) => d,
                    // A page with the whole picture beats no page.
                    Err(e) => {
                        eprintln!("media: #{id} is shown uncropped: {e:#}");
                        d
                    }
                })
            }
            None => Value::from(()),
        };
        if let Some(memo) = self.memo.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            memo.insert(key, v.clone());
        }
        Ok(v)
    }
}

impl SiteExtension for MediaExtension {
    fn extend_env(&self, env: &mut minijinja::Environment<'static>) {
        let me = Arc::new(self.clone());
        env.add_function(
            "media",
            move |state: &State, id: Value, options: Kwargs| -> Result<Value, Error> {
                let wrong = |m: String| Error::new(ErrorKind::InvalidOperation, m);
                let ratio = options.get::<Option<String>>("ratio")?;
                let rendition = options.get::<Option<String>>("rendition")?;
                let shape = match (ratio, rendition) {
                    (None, None) => None,
                    (Some(r), None) => Some(Shape::from(Ratio::parse(&r).ok_or_else(|| {
                        wrong(
                            "media(id, ratio): a ratio is two numbers from 1 to 100, \"16:9\""
                                .into(),
                        )
                    })?)),
                    (None, Some(n)) => Some(me.store.rendition(&n).ok_or_else(|| {
                        wrong(format!(
                            "media(id, rendition): [media.renditions] has no \"{n}\""
                        ))
                    })?),
                    (Some(_), Some(_)) => {
                        return Err(wrong(
                            "media(id): give a ratio or a rendition, not both".into(),
                        ));
                    }
                };
                options.assert_all_used()?;
                me.lookup_once(state, &id, shape)
            },
        );
    }

    fn begin_bulk(&self) -> anyhow::Result<()> {
        *self.memo.lock().unwrap_or_else(|p| p.into_inner()) = Some(HashMap::new());
        Ok(())
    }

    fn end_bulk(&self) {
        *self.memo.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}
