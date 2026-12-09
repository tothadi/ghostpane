//! Pixel comparison of two frames (compare mode). It follows the method of pixelmatch (Mapbox): a
//! colour difference counts when it exceeds a threshold in the YIQ colour space (close to how people
//! see brightness and colour), and a difference that looks like anti-aliasing (the same edge drawn
//! a little differently) doesn't count. Changed pixels are then grouped into regions. The colour
//! distance is from Kotsarenko and Ramos, "Measuring perceived color difference using YIQ NTSC
//! transmission color space in mobile applications" (2010); the anti-aliasing test from Vyšniauskas,
//! "Anti-aliased pixel and intensity slope detector" (2009), as pixelmatch uses them.

/// The result of [`diff`].
pub struct VisualDiff {
    pub width: u32,
    pub height: u32,
    /// How many pixels differ.
    pub differing: usize,
    /// Which pixels differ, row by row.
    pub changed: Vec<bool>,
    /// Boxes around groups of changed pixels (x, y, width, height), the largest first.
    pub regions: Vec<[u32; 4]>,
}

impl VisualDiff {
    /// The share of differing pixels (0 to 1).
    pub fn ratio(&self) -> f64 {
        let total = self.width as usize * self.height as usize;
        if total == 0 { 0.0 } else { self.differing as f64 / total as f64 }
    }

    /// An image for people: B faded to grey, with the changed pixels in red.
    pub fn image(&self, b: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; b.len()];
        for (i, changed) in self.changed.iter().enumerate() {
            let o = i * 4;
            if *changed {
                out[o..o + 4].copy_from_slice(&[230, 30, 60, 255]);
            } else {
                let y = luma(&b[o..o + 4]);
                let v = (255.0 - (255.0 - y) * 0.15) as u8;
                out[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        out
    }
}

/// Draws a frame (2 pixels, red) around each region onto an RGBA image, so small differences stand out.
pub fn frame_regions(rgba: &mut [u8], width: u32, height: u32, regions: &[[u32; 4]]) {
    const PAD: u32 = 3;
    let mut put = |x: u32, y: u32| {
        if x < width && y < height {
            let o = ((y * width + x) * 4) as usize;
            rgba[o..o + 4].copy_from_slice(&[230, 30, 60, 255]);
        }
    };
    for r in regions {
        let (x0, y0) = (r[0].saturating_sub(PAD), r[1].saturating_sub(PAD));
        let (x1, y1) = (r[0] + r[2] + PAD, r[1] + r[3] + PAD);
        for t in 0..2 {
            for x in x0..=x1 {
                put(x, y0 + t);
                put(x, y1.saturating_sub(t));
            }
            for y in y0..=y1 {
                put(x0 + t, y);
                put(x1.saturating_sub(t), y);
            }
        }
    }
}

/// The default threshold: 0 is exact, 1 lets everything pass.
pub const THRESHOLD: f64 = 0.1;
/// The largest YIQ difference (black against white).
const MAX_YIQ_DELTA: f64 = 35215.0;
/// Changed pixels are grouped in cells of this many CSS pixels.
const CELL: u32 = 16;

/// Compares two RGBA images of the same size. Pixels inside `masks` (x, y, width, height) don't count.
pub fn diff(a: &[u8], b: &[u8], width: u32, height: u32, masks: &[[i32; 4]], threshold: f64) -> VisualDiff {
    let (w, h) = (width as usize, height as usize);
    assert!(a.len() >= w * h * 4 && b.len() >= w * h * 4, "images smaller than {width}x{height}");
    let max_delta = MAX_YIQ_DELTA * threshold * threshold;
    let masked = |x: usize, y: usize| {
        masks.iter().any(|m| {
            let (x, y) = (x as i32, y as i32);
            x >= m[0] && x < m[0] + m[2] && y >= m[1] && y < m[1] + m[3]
        })
    };
    let mut changed = vec![false; w * h];
    let mut differing = 0;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            if a[i..i + 4] == b[i..i + 4] || masked(x, y) {
                continue;
            }
            let delta = color_delta(&a[i..i + 4], &b[i..i + 4], false).abs();
            if delta <= max_delta {
                continue;
            }
            if antialiased(a, x, y, w, h, b) || antialiased(b, x, y, w, h, a) {
                continue;
            }
            changed[y * w + x] = true;
            differing += 1;
        }
    }
    let regions = regions(&changed, width, height);
    VisualDiff { width, height, differing, changed, regions }
}

/// A pixel blended onto white (transparent pages show white in Chrome).
fn blend(p: &[u8]) -> (f64, f64, f64) {
    let a = p[3] as f64 / 255.0;
    let mix = |c: u8| 255.0 + (c as f64 - 255.0) * a;
    (mix(p[0]), mix(p[1]), mix(p[2]))
}

fn luma(p: &[u8]) -> f64 {
    let (r, g, b) = blend(p);
    r * 0.298_895_31 + g * 0.586_622_47 + b * 0.114_482_23
}

/// Squared YIQ distance between two pixels (or their brightness difference only, with `y_only`), signed:
/// negative when the first pixel is brighter.
fn color_delta(p: &[u8], q: &[u8], y_only: bool) -> f64 {
    let (r1, g1, b1) = blend(p);
    let (r2, g2, b2) = blend(q);
    let y = |r: f64, g: f64, b: f64| r * 0.298_895_31 + g * 0.586_622_47 + b * 0.114_482_23;
    let (y1, y2) = (y(r1, g1, b1), y(r2, g2, b2));
    let dy = y1 - y2;
    if y_only {
        return dy;
    }
    let i = |r: f64, g: f64, b: f64| r * 0.595_977_99 - g * 0.274_176_10 - b * 0.321_801_89;
    let q = |r: f64, g: f64, b: f64| r * 0.211_470_17 - g * 0.522_617_11 + b * 0.311_146_94;
    let di = i(r1, g1, b1) - i(r2, g2, b2);
    let dq = q(r1, g1, b1) - q(r2, g2, b2);
    let delta = 0.5053 * dy * dy + 0.299 * di * di + 0.1957 * dq * dq;
    if y1 > y2 { -delta } else { delta }
}

/// Does pixel (x, y) of `img` look like anti-aliasing: on an edge between a darker and a brighter
/// neighbour, where either neighbour sits in a flat area in both images?
fn antialiased(img: &[u8], x: usize, y: usize, w: usize, h: usize, other: &[u8]) -> bool {
    let (x0, y0) = (x.saturating_sub(1), y.saturating_sub(1));
    let (x2, y2) = ((x + 1).min(w - 1), (y + 1).min(h - 1));
    let at = |x: usize, y: usize| (y * w + x) * 4;
    let mut zeroes = usize::from(x == x0 || x == x2 || y == y0 || y == y2);
    let (mut min, mut max) = (0.0, 0.0);
    let (mut min_at, mut max_at) = ((0, 0), (0, 0));
    let p = at(x, y);
    for ny in y0..=y2 {
        for nx in x0..=x2 {
            if nx == x && ny == y {
                continue;
            }
            let q = at(nx, ny);
            let delta = color_delta(&img[p..p + 4], &img[q..q + 4], true);
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min {
                min = delta;
                min_at = (nx, ny);
            } else if delta > max {
                max = delta;
                max_at = (nx, ny);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    (many_siblings(img, min_at, w, h) && many_siblings(other, min_at, w, h))
        || (many_siblings(img, max_at, w, h) && many_siblings(other, max_at, w, h))
}

/// Has the pixel at least three neighbours of exactly its colour?
fn many_siblings(img: &[u8], (x, y): (usize, usize), w: usize, h: usize) -> bool {
    let (x0, y0) = (x.saturating_sub(1), y.saturating_sub(1));
    let (x2, y2) = ((x + 1).min(w - 1), (y + 1).min(h - 1));
    let p = (y * w + x) * 4;
    let mut zeroes = usize::from(x == x0 || x == x2 || y == y0 || y == y2);
    for ny in y0..=y2 {
        for nx in x0..=x2 {
            if nx == x && ny == y {
                continue;
            }
            let q = (ny * w + nx) * 4;
            if img[p..p + 4] == img[q..q + 4] {
                zeroes += 1;
                if zeroes > 2 {
                    return true;
                }
            }
        }
    }
    false
}

/// Groups changed pixels: cells of [`CELL`] pixels with a change, joined when they touch (also
/// diagonally), give one box each, the largest first.
fn regions(changed: &[bool], width: u32, height: u32) -> Vec<[u32; 4]> {
    let (cw, ch) = (width.div_ceil(CELL) as usize, height.div_ceil(CELL) as usize);
    let mut cells = vec![false; cw * ch];
    for (i, c) in changed.iter().enumerate() {
        if *c {
            let (x, y) = (i as u32 % width, i as u32 / width);
            cells[(y / CELL) as usize * cw + (x / CELL) as usize] = true;
        }
    }
    let mut seen = vec![false; cells.len()];
    let mut boxes = Vec::new();
    for start in 0..cells.len() {
        if !cells[start] || seen[start] {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(c) = stack.pop() {
            let (cx, cy) = (c % cw, c / cw);
            (x0, y0, x1, y1) = (x0.min(cx), y0.min(cy), x1.max(cx), y1.max(cy));
            for ny in cy.saturating_sub(1)..=(cy + 1).min(ch - 1) {
                for nx in cx.saturating_sub(1)..=(cx + 1).min(cw - 1) {
                    let n = ny * cw + nx;
                    if cells[n] && !seen[n] {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        // The box of the changed pixels inside these cells.
        let (px0, py0) = (x0 as u32 * CELL, y0 as u32 * CELL);
        let (px1, py1) = (((x1 as u32 + 1) * CELL).min(width), ((y1 as u32 + 1) * CELL).min(height));
        let (mut bx0, mut by0, mut bx1, mut by1) = (px1, py1, px0, py0);
        for y in py0..py1 {
            for x in px0..px1 {
                if changed[(y * width + x) as usize] {
                    (bx0, by0, bx1, by1) = (bx0.min(x), by0.min(y), bx1.max(x + 1), by1.max(y + 1));
                }
            }
        }
        boxes.push([bx0, by0, bx1 - bx0, by1 - by0]);
    }
    boxes.sort_by_key(|b| std::cmp::Reverse(b[2] as u64 * b[3] as u64));
    boxes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&paint(x, y));
            }
        }
        out
    }

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[test]
    fn same_images() {
        let a = image(64, 48, |x, _| if x < 20 { BLACK } else { WHITE });
        let d = diff(&a, &a, 64, 48, &[], THRESHOLD);
        assert_eq!((d.differing, d.regions.len()), (0, 0));
    }

    #[test]
    fn a_changed_block_is_one_region() {
        let a = image(100, 80, |_, _| WHITE);
        let b = image(100, 80, |x, y| if (30..50).contains(&x) && (10..20).contains(&y) { BLACK } else { WHITE });
        let d = diff(&a, &b, 100, 80, &[], THRESHOLD);
        assert_eq!(d.differing, 200);
        assert_eq!(d.regions, vec![[30, 10, 20, 10]]);
        assert!((d.ratio() - 0.025).abs() < 1e-9);
    }

    #[test]
    fn far_apart_changes_are_separate_regions() {
        let a = image(100, 100, |_, _| WHITE);
        let b = image(100, 100, |x, y| {
            if (2..12).contains(&x) && (2..6).contains(&y) || (70..90).contains(&x) && (60..90).contains(&y) { BLACK } else { WHITE }
        });
        let d = diff(&a, &b, 100, 100, &[], THRESHOLD);
        assert_eq!(d.regions, vec![[70, 60, 20, 30], [2, 2, 10, 4]]);
    }

    #[test]
    fn small_colour_shifts_and_masks_dont_count() {
        let a = image(40, 40, |_, _| [200, 200, 200, 255]);
        // A shade lighter: under the threshold.
        let b = image(40, 40, |x, y| if x < 10 && y < 10 { BLACK } else { [203, 203, 203, 255] });
        let d = diff(&a, &b, 40, 40, &[[0, 0, 10, 10]], THRESHOLD);
        assert_eq!(d.differing, 0);
    }

    #[test]
    fn a_shifted_edge_is_antialiasing() {
        // A dark block on white, with a grey edge column in A where B's block starts one column later.
        let a = image(30, 30, |x, _| match x {
            0..10 => BLACK,
            10 => [128, 128, 128, 255],
            _ => WHITE,
        });
        let b = image(30, 30, |x, _| match x {
            0..10 => BLACK,
            10 => [100, 100, 100, 255],
            _ => WHITE,
        });
        let d = diff(&a, &b, 30, 30, &[], THRESHOLD);
        assert_eq!(d.differing, 0, "{:?}", d.regions);
    }
}
