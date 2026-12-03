//! Recognise cipher-font glyphs by comparing their outlines with the template glyphs.
//!
//! Sans AI derives each per-document glyph from a template glyph by shuffling contour order,
//! rotating contour start points, splitting segments at their midpoints, and jittering every
//! point by up to 2 font units. None of that moves the drawn curve by more than the jitter,
//! so sampling outlines densely and comparing the point clouds identifies each glyph.
//!
//! Each glyph takes its nearest template letter, accepted only within `CONFIDENT`: the right
//! letter sits a few font units away and every other one tens of units away. Matching glyphs
//! independently (rather than as a one-to-one assignment) also handles fonts that draw one
//! letter with several glyphs, e.g. substitution alternates.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

use anyhow::{Context, Result};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// Font units between outline samples.
const SAMPLE_STEP: f64 = 6.0;
/// Font units; jitter moves curve extremes by about 2.
const BBOX_TOLERANCE: f64 = 15.0;
/// Largest symmetric chamfer distance (font units) accepted as a match.
const CONFIDENT: f64 = 12.0;

pub fn is_private_use(c: char) -> bool {
    ('\u{E000}'..'\u{F900}').contains(&c)
}

type Point = [f64; 2];

pub struct Cloud {
    points: Vec<Point>,
    bbox: [f64; 4],
}

impl Cloud {
    fn new(points: Vec<Point>) -> Option<Self> {
        if points.is_empty() {
            return None;
        }
        let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &[x, y] in &points {
            bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x), bbox[3].max(y)];
        }
        Some(Cloud { points, bbox })
    }

    fn near(&self, other: &Cloud) -> bool {
        self.bbox.iter().zip(&other.bbox).all(|(a, b)| (a - b).abs() < BBOX_TOLERANCE)
    }

    /// Mean distance from each of our points to the nearest point of `other`, or `None` once
    /// it is certain to exceed `limit`.
    fn mean_distance_within(&self, other: &Cloud, limit: f64) -> Option<f64> {
        let budget = limit * self.points.len() as f64;
        let mut total = 0.0;
        for &[x, y] in &self.points {
            total += other
                .points
                .iter()
                .map(|&[ox, oy]| (x - ox) * (x - ox) + (y - oy) * (y - oy))
                .fold(f64::INFINITY, f64::min)
                .sqrt();
            if total > budget {
                return None;
            }
        }
        Some(total / self.points.len() as f64)
    }

    /// Symmetric chamfer distance, if it is within `limit`.
    fn chamfer_within(&self, other: &Cloud, limit: f64) -> Option<f64> {
        let forward = self.mean_distance_within(other, limit)?;
        Some(forward + other.mean_distance_within(self, limit - forward)?)
    }
}

#[derive(Default)]
struct Sampler {
    points: Vec<Point>,
    current: Point,
    start: Point,
}

impl Sampler {
    fn segment(&mut self, control: &[Point]) {
        let mut hull = Vec::with_capacity(control.len() + 1);
        hull.push(self.current);
        hull.extend_from_slice(control);
        // The control polygon bounds the arc length, so this never undersamples.
        let length: f64 = hull.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum();
        let count = ((length / SAMPLE_STEP).ceil() as usize).max(1);
        let mut work = hull.clone();
        for i in 0..count {
            let t = i as f64 / count as f64;
            work.copy_from_slice(&hull);
            // de Casteljau
            for level in (1..work.len()).rev() {
                for k in 0..level {
                    work[k] = [
                        work[k][0] + t * (work[k + 1][0] - work[k][0]),
                        work[k][1] + t * (work[k + 1][1] - work[k][1]),
                    ];
                }
            }
            self.points.push(work[0]);
        }
        self.current = *control.last().expect("segment needs an end point");
    }
}

impl OutlineBuilder for Sampler {
    fn move_to(&mut self, x: f32, y: f32) {
        self.start = [x as f64, y as f64];
        self.current = self.start;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.segment(&[[x as f64, y as f64]]);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.segment(&[[x1 as f64, y1 as f64], [x as f64, y as f64]]);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.segment(&[[x1 as f64, y1 as f64], [x2 as f64, y2 as f64], [x as f64, y as f64]]);
    }
    fn close(&mut self) {
        if self.current != self.start {
            self.segment(&[self.start]);
        }
    }
}

/// Sampled outline of a glyph; `None` for glyphs without ink.
pub fn outline_cloud(face: &Face, glyph: GlyphId) -> Option<Cloud> {
    let mut sampler = Sampler::default();
    face.outline_glyph(glyph, &mut sampler)?;
    Cloud::new(sampler.points)
}

/// Unicode cmap entries of a font, code point -> glyph.
pub fn unicode_cmap(face: &Face) -> BTreeMap<u32, GlyphId> {
    let mut map = BTreeMap::new();
    if let Some(cmap) = face.tables().cmap {
        for subtable in cmap.subtables.into_iter().filter(|s| s.is_unicode()) {
            subtable.codepoints(|cp| {
                if let Some(glyph) = subtable.glyph_index(cp) {
                    map.entry(cp).or_insert(glyph);
                }
            });
        }
    }
    map
}

pub struct Template {
    chars: Vec<char>,
    clouds: Vec<Cloud>,
}

impl Template {
    pub fn parse(data: &[u8], style: &'static str) -> Result<Self> {
        let face = Face::parse(data, 0).with_context(|| format!("parsing {style} template"))?;
        let (mut chars, mut clouds) = (Vec::new(), Vec::new());
        for (cp, glyph) in unicode_cmap(&face) {
            // Space carries no shape and is never ciphered.
            if let (Some(c), Some(cloud)) = (char::from_u32(cp), outline_cloud(&face, glyph)) {
                chars.push(c);
                clouds.push(cloud);
            }
        }
        Ok(Template { chars, clouds })
    }

    /// The template letter nearest to `cloud`, if within `CONFIDENT`.
    fn nearest(&self, cloud: &Cloud) -> Option<(char, f64)> {
        self.clouds
            .iter()
            .zip(&self.chars)
            .filter(|(reference, _)| cloud.near(reference))
            .filter_map(|(reference, &c)| Some((c, cloud.chamfer_within(reference, CONFIDENT)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }
}

pub struct Match<K> {
    /// Glyphs recognised as template letters.
    pub chars: HashMap<K, char>,
    /// Offered glyphs that match no template letter.
    pub unmatched: usize,
    /// Index of the template the glyphs were matched against.
    pub template: usize,
}

impl<K> Match<K> {
    /// Whether the font is a Sans AI cipher rather than some other font that happens to use
    /// private-use code points (icon fonts): nearly every glyph must be a template letter.
    pub fn is_cipher(&self) -> bool {
        !self.chars.is_empty() && self.unmatched * 10 <= self.chars.len() + self.unmatched
    }
}

/// Recognise glyph outlines as template letters, choosing the template that fits best.
/// A template is abandoned as soon as too many glyphs fail it to pass `Match::is_cipher`.
pub fn identify<K: Eq + Hash>(clouds: Vec<(K, Cloud)>, templates: &[Template]) -> Match<K> {
    let total = clouds.len();
    let mut best: Option<(usize, f64, usize, Vec<Option<char>>)> = None;
    'templates: for (index, template) in templates.iter().enumerate() {
        let (mut unmatched, mut cost, mut found) = (0, 0.0, Vec::with_capacity(total));
        for (_, cloud) in &clouds {
            match template.nearest(cloud) {
                Some((c, distance)) => {
                    cost += distance;
                    found.push(Some(c));
                }
                None => {
                    unmatched += 1;
                    if unmatched * 10 > total {
                        continue 'templates;
                    }
                    found.push(None);
                }
            }
        }
        if best.as_ref().is_none_or(|b| unmatched < b.0 || (unmatched == b.0 && cost < b.1)) {
            best = Some((unmatched, cost, index, found));
        }
    }
    let Some((unmatched, _, template, found)) = best else {
        return Match { chars: HashMap::new(), unmatched: total, template: 0 };
    };
    let chars = clouds.into_iter().zip(found).filter_map(|((key, _), c)| Some((key, c?))).collect();
    Match { chars, unmatched, template }
}

/// Recognise glyph outlines against one known template, without giving up on misses.
pub fn identify_in<K: Eq + Hash>(clouds: Vec<(K, Cloud)>, template: &Template) -> HashMap<K, char> {
    clouds.into_iter().filter_map(|(key, cloud)| Some((key, template.nearest(&cloud)?.0))).collect()
}
