//! An SVG image's pixels, kept from frame to frame.
//!
//! An SVG `<img>` is drawn by replaying its tree: every path in it is handed to the renderer
//! again on every frame. A renderer that rasterizes paths on the CPU (`vello-gpu`) then pays for
//! the whole picture each frame, however little of the page changed: a page of text set as
//! glyph outlines is thousands of paths. With this cache a picture is rasterized once, with
//! `vello_cpu`, when it is first drawn, and drawn as an image after that.
//!
//! A picture already drawn, asked for at a scale it has no pixels for, gets them once it has
//! been asked for at that scale on two paints running. Until then it is drawn:
//!
//! - from the pixels of a scale within [`NEAR`] of it, stretched. A box whose edges are
//!   snapped to whole pixels changes height by a pixel or two as the page scrolls, and a
//!   picture that fills it (`preserveAspectRatio="none"`) changes scale with it.
//! - otherwise (a zoom) from its paths.
//!
//! A picture that is rotated or skewed, larger than [`MAX_SIDE`], or more than a paint's
//! [`PAINT_BUDGET`] of pixels is always drawn from its paths.
//!
//! Pixels are kept by tree, not by the node that shows it: a page that makes its nodes again
//! around the same pictures keeps their pixels, and one picture shown at several sizes keeps
//! pixels for up to [`MAX_SCALES`] of them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use anyrender::ImageRenderer as _;
use anyrender_svg::usvg;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use kurbo::Affine;
use peniko::{Blob, ImageAlphaType, ImageData, ImageFormat, ImageQuality};

/// The longest side of a cached picture, in device pixels: within every GPU's texture limit.
const MAX_SIDE: u32 = 4096;
/// How many device pixels may be rasterized during one paint. Pictures past it are drawn as
/// they would be without new pixels, and wait for a later paint, so that a page of new
/// pictures does not stall a frame.
const PAINT_BUDGET: u64 = 6_000_000;
/// How far a picture's scale may be from the one its pixels were made at for them to be drawn
/// stretched, as a fraction.
const NEAR: f64 = 0.04;
/// The most scales one picture keeps pixels for.
const MAX_SCALES: usize = 4;
/// Pixels not drawn for this many paints are let go.
const KEEP_FOR: u64 = 600;
/// The most bytes of pixels kept; past it the least recently drawn go first.
const MAX_BYTES: u64 = 128 * 1024 * 1024;

/// A scale a picture was asked for at.
struct Scale {
    scale: (f64, f64),
    /// The paint that last asked for it.
    seen: u64,
    /// Its pixels, once made.
    image: Option<ImageData>,
}

struct Entry {
    /// The tree the key's address belonged to, to tell it from a later one at the same address.
    tree: Weak<usvg::Tree>,
    /// The paint that first drew the picture, the one that last did, and the one before that.
    first: u64,
    seen: u64,
    before: u64,
    scales: Vec<Scale>,
}

#[derive(Default)]
struct Cache {
    paint: u64,
    budget: u64,
    /// By the tree's address.
    entries: HashMap<usize, Entry>,
    renderer: Option<VelloCpuImageRenderer>,
    /// `BLITZ_SVG_RASTER_CACHE=0` in the environment: every picture from its paths.
    off: Option<bool>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Called once at the start of each paint of a document.
pub(crate) fn begin_paint() {
    CACHE.with_borrow_mut(|cache| {
        cache.paint += 1;
        cache.budget = PAINT_BUDGET;
        if cache.off.is_none() {
            cache.off = Some(std::env::var_os("BLITZ_SVG_RASTER_CACHE").is_some_and(|v| v == "0"));
        }
        if cache.paint % 64 == 0 {
            cache.evict();
        }
    });
}

/// A picture as an image: its pixels, where to draw them, and how to sample them.
pub(crate) struct Drawn {
    pub image: ImageData,
    pub transform: Affine,
    pub quality: ImageQuality,
}

/// The pixels of `tree` drawn through `transform`, if they are kept or can be made now.
/// `None` means: draw the tree from its paths.
pub(crate) fn image(tree: &Arc<usvg::Tree>, transform: Affine) -> Option<Drawn> {
    let [a, b, c, d, e, f] = transform.as_coeffs();
    if b != 0.0 || c != 0.0 || a.is_nan() || d.is_nan() || a <= 0.0 || d <= 0.0 {
        return None;
    }
    let scale = (a, d);
    let size = pixel_size(tree, scale)?;
    // The pixels are of the picture at a whole device pixel, so that is where they are drawn:
    // at most half a pixel from where its paths would be.
    let place = Affine::translate((e.round(), f.round()));

    CACHE.with_borrow_mut(|cache| {
        if cache.off == Some(true) {
            return None;
        }
        let paint = cache.paint;
        let entry = cache
            .entries
            .entry(Arc::as_ptr(tree) as usize)
            .and_modify(|entry| {
                if !entry.tree.upgrade().is_some_and(|t| Arc::ptr_eq(&t, tree)) {
                    // Another tree, where one that is gone was.
                    *entry = Entry::new(tree, paint);
                }
            })
            .or_insert_with(|| Entry::new(tree, paint));
        if entry.seen != paint {
            entry.before = entry.seen;
            entry.seen = paint;
            // Scales asked for in passing, as a zoom leaves behind it.
            let before = entry.before;
            entry
                .scales
                .retain(|s| s.image.is_some() || s.seen >= before);
        }

        let at = match entry.scales.iter().position(|s| s.scale == scale) {
            Some(at) => at,
            None => {
                entry.scales.push(Scale {
                    scale,
                    // Not asked for before this paint.
                    seen: paint,
                    image: None,
                });
                entry.scales.len() - 1
            }
        };
        // New pixels: at once for a picture first drawn in this paint, and otherwise for a
        // scale that the paint before this one asked for too.
        let settled = entry.first == paint
            || (entry.scales[at].seen < paint && entry.scales[at].seen >= entry.before);
        entry.scales[at].seen = paint;
        let pixels = u64::from(size.0) * u64::from(size.1);
        if entry.scales[at].image.is_none() && settled && pixels <= cache.budget {
            cache.budget -= pixels;
            let renderer = match &mut cache.renderer {
                Some(renderer) => {
                    renderer.resize(size.0, size.1);
                    renderer
                }
                none => none.insert(VelloCpuImageRenderer::new(size.0, size.1)),
            };
            let mut data = Vec::new();
            renderer.render_to_vec(
                |scene| {
                    anyrender_svg::render_svg_tree(scene, tree, Affine::scale_non_uniform(a, d))
                },
                &mut data,
            );
            entry.scales[at].image = Some(ImageData {
                data: Blob::new(Arc::new(data)),
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
                width: size.0,
                height: size.1,
            });
            entry.forget_scales();
        }

        // The pixels of this scale, or of the nearest one that is near enough.
        let from = entry
            .scales
            .iter()
            .filter(|s| s.image.is_some() && near(s.scale, scale))
            .min_by(|x, y| distance(x.scale, scale).total_cmp(&distance(y.scale, scale)))?;
        Some(Drawn {
            image: from.image.clone()?,
            transform: place
                * Affine::scale_non_uniform(scale.0 / from.scale.0, scale.1 / from.scale.1),
            // Pixel for pixel where the scale is the pixels' own.
            quality: if from.scale == scale {
                ImageQuality::Low
            } else {
                ImageQuality::Medium
            },
        })
    })
}

/// The size of `tree` in device pixels at `scale`, if it is one to keep pixels of.
fn pixel_size(tree: &usvg::Tree, scale: (f64, f64)) -> Option<(u32, u32)> {
    let width = (scale.0 * tree.size().width() as f64).ceil();
    let height = (scale.1 * tree.size().height() as f64).ceil();
    let side = 1.0..=MAX_SIDE as f64;
    (side.contains(&width) && side.contains(&height)).then_some((width as u32, height as u32))
}

/// How far apart two scales are, as a fraction, on the axis where they differ most.
fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 / b.0 - 1.0).abs().max((a.1 / b.1 - 1.0).abs())
}

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    distance(a, b) <= NEAR
}

impl Entry {
    fn new(tree: &Arc<usvg::Tree>, paint: u64) -> Self {
        Self {
            tree: Arc::downgrade(tree),
            first: paint,
            seen: 0,
            before: 0,
            scales: Vec::new(),
        }
    }

    /// Let go of the pixels of the scales least recently asked for, past [`MAX_SCALES`].
    fn forget_scales(&mut self) {
        while self.scales.iter().filter(|s| s.image.is_some()).count() > MAX_SCALES {
            let oldest = self
                .scales
                .iter()
                .enumerate()
                .filter(|(_, s)| s.image.is_some())
                .min_by_key(|(_, s)| s.seen)
                .map(|(at, _)| at);
            match oldest {
                Some(at) => drop(self.scales.remove(at)),
                None => break,
            }
        }
    }

    fn bytes(&self) -> u64 {
        self.scales
            .iter()
            .filter_map(|s| s.image.as_ref())
            .map(|image| u64::from(image.width) * u64::from(image.height) * 4)
            .sum()
    }
}

impl Cache {
    fn evict(&mut self) {
        let paint = self.paint;
        self.entries
            .retain(|_, entry| paint - entry.seen < KEEP_FOR && entry.tree.strong_count() > 0);
        let mut bytes: u64 = self.entries.values().map(Entry::bytes).sum();
        if bytes > MAX_BYTES {
            let mut by_age: Vec<(u64, usize)> = self
                .entries
                .iter()
                .map(|(key, entry)| (entry.seen, *key))
                .collect();
            by_age.sort_unstable();
            for (_, key) in by_age {
                if bytes <= MAX_BYTES {
                    break;
                }
                if let Some(entry) = self.entries.remove(&key) {
                    bytes -= entry.bytes();
                }
            }
        }
    }
}
