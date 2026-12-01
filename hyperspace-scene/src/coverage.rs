// SPDX-License-Identifier: GPL-3.0-or-later
/// The sampled representation, before SDF coverage and material tint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SampleEncoding {
    #[default]
    LinearPremultiplied,
    Opaque,
    SrgbPremultiplied,
}

/// Cells known to contain exclusively zero-alpha source texels. A zero bit
/// makes no claim, including on GPU-only windows that the CPU cannot inspect.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct AlphaCoverage {
    pub empty: [u32; 2],
    pub encoding: SampleEncoding,
    /// Largest normalized base texel dimension, for conservative filter support.
    pub texel_uv: f32,
}
impl AlphaCoverage {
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
            let covered = (top..bottom).any(|row| {
                let row = (row * w) as usize;
                bgra[(row + left as usize) * 4..(row + right as usize) * 4]
                    .chunks_exact(4)
                    .any(|p| p[3] != 0)
            });
            let word = &mut self.empty[(i / 32) as usize];
            let bit = 1 << (i % 32);
            if covered { *word &= !bit } else { *word |= bit }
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
        px[i] = 0;
        mask.update([17, 19], &px, &[[0, 0, 0, 0], [16, 18, 17, 19]]);
        assert_eq!(mask.empty, [u32::MAX; 2]);
    }
}
