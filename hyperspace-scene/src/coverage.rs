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
    pub encoding: SampleEncoding,
    /// Largest normalized base texel dimension, for conservative filter support.
    pub texel_uv: f32,
}
impl AlphaCoverage {
    pub fn has_solid(self) -> bool {
        self.encoding == SampleEncoding::Opaque || self.solid != [0; 2]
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
        if self.fully_solid() {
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
#[cfg(test)]
mod tests {
    use super::*;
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
