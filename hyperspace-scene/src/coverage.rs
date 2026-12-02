// SPDX-License-Identifier: GPL-3.0-or-later
/// The sampled representation, before SDF coverage and material tint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SampleEncoding {
    #[default]
    LinearPremultiplied,
    Opaque,
    SrgbPremultiplied,
}

/// Base-texel alpha certificates in an 8 by 8 grid. A clear bit makes no claim.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct AlphaCoverage {
    pub empty: [u32; 2],
    /// Every base texel in a set cell has alpha 255 (or a producer guarantee).
    pub solid: [u32; 2],
    /// Texel-exact opaque rectangle retained across damages outside its interior.
    pub opaque_interior: [f32; 4],
    /// Two disjoint rectangles whose complete texel data has one opaque colour.
    pub constant_rects: [[f32; 4]; 2],
    pub constant_rgb: [u8; 3],
    pub encoding: SampleEncoding,
    /// Largest normalized base texel dimension, for conservative filter support.
    pub texel_uv: f32,
}
impl AlphaCoverage {
    pub fn has_solid(self) -> bool {
        self.encoding == SampleEncoding::Opaque
            || self.solid != [0; 2]
            || self.opaque_interior[2] > self.opaque_interior[0]
    }
    pub fn fully_solid(self) -> bool {
        self.encoding == SampleEncoding::Opaque || self.solid == [u32::MAX; 2]
    }
    /// The caller expands the footprint for filtering and SDF antialiasing.
    pub fn solid_rect(self, bounds: [f32; 4]) -> bool {
        if bounds[0] > bounds[2]
            || bounds[1] > bounds[3]
            || bounds
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return false;
        }
        let r = self.opaque_interior;
        if self.fully_solid()
            || (r[2] > r[0]
                && r[3] > r[1]
                && bounds[0] >= r[0]
                && bounds[1] >= r[1]
                && bounds[2] <= r[2]
                && bounds[3] <= r[3])
        {
            return true;
        }
        let [x0, y0, x1, y1] = bounds.map(|v| ((v * 8.).floor() as u32).min(7));
        (y0..=y1).all(|y| {
            (x0..=x1).all(|x| {
                let cell = y * 8 + x;
                self.solid[(cell / 32) as usize] & (1 << (cell % 32)) != 0
            })
        })
    }
    /// Called on an already validated BGRA source. Damage uses half-open texel bounds.
    /// Recompute each affected cell once, including when its last visible texel disappears.
    pub fn update(&mut self, [w, h]: [u32; 2], bgra: &[u8], damage: &[[u32; 4]]) {
        self.texel_uv = 1. / w.min(h) as f32;
        let mut touched = 0u64;
        for &[left, top, right, bottom] in damage {
            if left == right || top == bottom {
                continue;
            }
            for y in top * 8 / h..=(bottom - 1) * 8 / h {
                for x in left * 8 / w..=(right - 1) * 8 / w {
                    touched |= 1 << (y * 8 + x)
                }
            }
        }
        if touched != 0 {
            // Evidence may only grow from a fully uploaded image. Partial
            // updates can retain or invalidate previously certified texels.
            let full = damage.contains(&[0, 0, w, h]);
            let invalidate = |r: [f32; 4], pixel_ok: &dyn Fn(&[u8]) -> bool| {
                let bounds = [
                    (r[0] * w as f32).round() as u32,
                    (r[1] * h as f32).round() as u32,
                    (r[2] * w as f32).round() as u32,
                    (r[3] * h as f32).round() as u32,
                ];
                damage.iter().any(|&[x, y, rr, b]| {
                    let l = x.max(bounds[0]);
                    let r = rr.min(bounds[2]);
                    l < r
                        && (y.max(bounds[1])..b.min(bounds[3])).any(|row| {
                            let start = (row as usize * w as usize + l as usize) * 4;
                            let end = (row as usize * w as usize + r as usize) * 4;
                            bgra[start..end].chunks_exact(4).any(|p| !pixel_ok(p))
                        })
                })
            };
            if full {
                self.opaque_interior = central_runs(w, h, bgra, |p| p[3] == 255)[0];
            } else if invalidate(self.opaque_interior, &|p| p[3] == 0xff) {
                self.opaque_interior = [0.; 4];
            }
            if full {
                let mut seeds = [0u32; 16];
                for (i, seed) in seeds.iter_mut().enumerate() {
                    let x = ((2 * (i % 4) + 1) * w as usize / 8).min(w as usize - 1);
                    let y = ((2 * (i / 4) + 1) * h as usize / 8).min(h as usize - 1);
                    let j = 4 * (y * w as usize + x);
                    *seed = u32::from_ne_bytes(bgra[j..j + 4].try_into().unwrap());
                }
                let bg = seeds
                    .iter()
                    .copied()
                    .filter(|s| s.to_ne_bytes()[3] == 255)
                    .max_by_key(|s| seeds.iter().filter(|v| *v == s).count());
                if let Some(value) = bg {
                    let rgba = value.to_ne_bytes();
                    self.constant_rects = central_runs(w, h, bgra, |p| p == rgba);
                    self.constant_rgb = [rgba[2], rgba[1], rgba[0]];
                } else {
                    self.constant_rects = [[0.; 4]; 2];
                }
            } else {
                let [r, g, b] = self.constant_rgb;
                for rect in &mut self.constant_rects {
                    if invalidate(*rect, &|p| p == [b, g, r, 255]) {
                        *rect = [0.; 4];
                    }
                }
            }
        }
        while touched != 0 {
            let i = touched.trailing_zeros();
            touched &= touched - 1;
            let x = i % 8;
            let y = i / 8;
            let (left, right) = ((x * w).div_ceil(8), ((x + 1) * w).div_ceil(8));
            let (top, bottom) = ((y * h).div_ceil(8), ((y + 1) * h).div_ceil(8));
            let mut empty = true;
            let mut solid = true;
            for row in top..bottom {
                let row = (row * w) as usize;
                for pixel in
                    bgra[(row + left as usize) * 4..(row + right as usize) * 4].chunks_exact(4)
                {
                    empty &= pixel[3] == 0;
                    solid &= pixel[3] == 255;
                    if !empty && !solid {
                        break;
                    }
                }
                if !empty && !solid {
                    break;
                }
            }
            let index = (i / 32) as usize;
            let bit = 1 << (i % 32);
            self.empty[index] = (self.empty[index] & !bit) | if empty { bit } else { 0 };
            self.solid[index] = (self.solid[index] & !bit)
                | if solid && left < right && top < bottom {
                    bit
                } else {
                    0
                };
        }
    }
}
/// Certify a wide central rectangle using the opaque run of each row. Test
/// progressively inset column spans so rounded decorations cannot exclude
/// an entire 1/8-width strip, and any transparent hole breaks the run.
fn central_runs(w: u32, h: u32, bgra: &[u8], same: impl Fn(&[u8]) -> bool) -> [[f32; 4]; 2] {
    let mid = w as usize / 2;
    let mut starts = [0u32; 9];
    let mut candidates = Vec::new();
    for y in 0..=h {
        let (mut left, mut right) = (mid, mid);
        if y < h {
            let row = &bgra[y as usize * w as usize * 4..(y + 1) as usize * w as usize * 4];
            while left > 0 && same(&row[(left - 1) * 4..left * 4]) {
                left -= 1;
            }
            while right < w as usize && same(&row[right * 4..(right + 1) * 4]) {
                right += 1;
            }
        }
        for (k, inset) in [0, 1, 2, 4, 8, 16, 32, 64, 128].into_iter().enumerate() {
            if inset * 2 >= w {
                continue;
            }
            if left > inset as usize || right < (w - inset) as usize || y == h {
                if y > starts[k] {
                    candidates.push([inset, starts[k], w - inset, y]);
                }
                starts[k] = y + 1;
            }
        }
    }
    let area = |r: &&[u32; 4]| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]);
    let a = candidates
        .iter()
        .max_by_key(area)
        .copied()
        .unwrap_or_default();
    let b = candidates
        .iter()
        .filter(|r| r[3] <= a[1] || r[1] >= a[3])
        .max_by_key(area)
        .copied()
        .unwrap_or_default();
    [a, b].map(|v| {
        [
            v[0] as f32 / w as f32,
            v[1] as f32 / h as f32,
            v[2] as f32 / w as f32,
            v[3] as f32 / h as f32,
        ]
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_partial_colour_change_with_opaque_alpha_withdraws_only_its_field() {
        let mut pixels = [32, 64, 128, 255].repeat(64 * 64);
        for x in 0..64 {
            pixels[(32 * 64 + x) * 4] = 77;
        }
        let mut mask = AlphaCoverage::default();
        mask.update([64, 64], &pixels, &[[0, 0, 64, 64]]);
        assert_eq!(mask.constant_rgb, [128, 64, 32]);
        assert!(mask.constant_rects.iter().all(|r| r[2] > r[0]));
        let prior = mask.constant_rects;
        pixels[(3 * 64 + 3) * 4] = 0;
        mask.update([64, 64], &pixels, &[[3, 3, 4, 4]]);
        let affected = prior.iter().position(|r| r[1] == 0.).unwrap();
        assert_eq!(mask.constant_rects[affected], [0.; 4]);
        assert_eq!(mask.constant_rects[1 - affected], prior[1 - affected]);
        assert!(mask.fully_solid());
        pixels[(40 * 64 + 2) * 4 + 3] = 0;
        mask.update([64, 64], &pixels, &[[2, 40, 3, 41]]);
        assert!(!mask.solid_rect([2. / 64., 40. / 64., 2. / 64., 40. / 64.]));
    }
    #[test]
    fn a_partial_commit_reopens_and_clears_only_its_affected_cells() {
        let mut px = vec![0; 17 * 19 * 4];
        let mut mask = AlphaCoverage::default();
        mask.update([17, 19], &px, &[[0, 0, 17, 19]]);
        assert_eq!(mask.empty, [u32::MAX; 2]);
        let i = 4 * (17 * 18 + 16) + 3;
        px[i] = 1;
        mask.update([17, 19], &px, &[[16, 18, 17, 19]]);
        assert_eq!(mask.empty, [u32::MAX, 0x7fffffff]);
        assert_eq!(mask.solid, [0; 2]);
        px[i] = 0;
        mask.update([17, 19], &px, &[[0, 0, 0, 0], [16, 18, 17, 19]]);
        assert_eq!(mask.empty, [u32::MAX; 2]);
    }
    #[test]
    fn solid_proof_is_withdrawn_by_one_changed_alpha() {
        let mut px = vec![255; 17 * 19 * 4];
        let mut mask = AlphaCoverage::default();
        mask.update([17, 19], &px, &[[0, 0, 17, 19]]);
        assert!(mask.fully_solid());
        px[(17 * 18 + 16) * 4 + 3] = 254;
        mask.update([17, 19], &px, &[[16, 18, 17, 19]]);
        assert!(!mask.fully_solid());
        assert!(mask.solid_rect([0., 0., 0.5, 0.5]));
        assert!(!mask.solid_rect([0.75, 0.75, 1., 1.]));
        assert!(!mask.solid_rect([1., 0., 0., 1.]));
    }
}
