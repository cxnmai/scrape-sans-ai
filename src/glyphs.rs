//! Recognise cipher-font glyphs by comparing their outlines with the template glyphs.
//!
//! Sans AI derives each per-document glyph from a template glyph by shuffling contour order,
//! rotating contour start points, splitting segments at their midpoints, and jittering every
//! point by up to 2 font units. None of that moves the drawn curve by more than the jitter,
//! so sampling outlines densely and comparing the point clouds identifies each glyph.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

use anyhow::{Context, Result};
use pathfinding::kuhn_munkres::kuhn_munkres_min;
use pathfinding::matrix::Matrix;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// Font units between outline samples.
const SAMPLE_STEP: f64 = 6.0;
/// Font units; jitter moves curve extremes by about 2.
const BBOX_TOLERANCE: f64 = 15.0;
/// Largest symmetric chamfer distance (font units) accepted as a confident match.
pub const CONFIDENT: f64 = 12.0;
/// Cost of pairs ruled out by the bounding-box prefilter.
const UNRELATED: f64 = 1e6;
/// Fixed-point scale for the integer Hungarian solver.
const COST_SCALE: f64 = 1000.0;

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

    /// Mean distance from each of our points to the nearest point of `other`.
    fn mean_distance_to(&self, other: &Cloud) -> f64 {
        let total: f64 = self
            .points
            .iter()
            .map(|&[x, y]| {
                other
                    .points
                    .iter()
                    .map(|&[ox, oy]| (x - ox) * (x - ox) + (y - oy) * (y - oy))
                    .fold(f64::INFINITY, f64::min)
                    .sqrt()
            })
            .sum();
        total / self.points.len() as f64
    }

    fn chamfer(&self, other: &Cloud) -> f64 {
        self.mean_distance_to(other) + other.mean_distance_to(self)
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
}

pub struct Match<K> {
    pub chars: HashMap<K, char>,
    /// Largest per-glyph distance among the assignments, in font units.
    pub worst: f64,
    /// Glyphs matched within `CONFIDENT`, out of `glyphs` inked glyphs offered.
    confident: usize,
    glyphs: usize,
}

impl<K> Match<K> {
    /// Whether the font is a Sans AI cipher rather than some other font that happens to use
    /// private-use code points (icon fonts): nearly every glyph must be a template letter.
    pub fn is_cipher(&self) -> bool {
        self.glyphs > 0 && self.confident * 10 >= self.glyphs * 9
    }
}

/// Assign each glyph outline a template character, choosing the template that fits best.
///
/// The cipher is a bijection, so the assignment is solved jointly (Hungarian algorithm)
/// instead of taking each glyph's nearest template character independently.
pub fn identify<K: Eq + Hash + Clone>(clouds: Vec<(K, Cloud)>, templates: &[Template]) -> Match<K> {
    let mut best: Option<(f64, &Template, Vec<usize>, Vec<f64>)> = None;
    for template in templates {
        let rows = clouds.len();
        let columns = template.chars.len().max(rows); // padding columns stand for "no match"
        let mut cost = vec![UNRELATED; rows * columns];
        for (i, (_, cloud)) in clouds.iter().enumerate() {
            for (j, reference) in template.clouds.iter().enumerate() {
                if cloud.near(reference) {
                    cost[i * columns + j] = cloud.chamfer(reference);
                }
            }
        }
        let fixed = cost.iter().map(|c| (c * COST_SCALE) as i64).collect();
        let (total, assignment) = if rows == 0 {
            (0, Vec::new())
        } else {
            kuhn_munkres_min(&Matrix::from_vec(rows, columns, fixed).expect("matrix dimensions"))
        };
        let total = total as f64 / COST_SCALE;
        if best.as_ref().is_none_or(|(score, ..)| total < *score) {
            best = Some((total, template, assignment, cost));
        }
    }
    let Some((_, template, assignment, cost)) = best else {
        return Match { chars: HashMap::new(), worst: UNRELATED, confident: 0, glyphs: clouds.len() };
    };
    let columns = template.chars.len().max(clouds.len());
    let mut chars = HashMap::new();
    let mut worst: f64 = 0.0;
    let mut confident = 0;
    for (i, &j) in assignment.iter().enumerate() {
        let c = cost[i * columns + j];
        worst = worst.max(c);
        confident += usize::from(c <= CONFIDENT);
        if c < UNRELATED {
            chars.insert(clouds[i].0.clone(), template.chars[j]);
        }
    }
    Match { chars, worst, confident, glyphs: clouds.len() }
}
