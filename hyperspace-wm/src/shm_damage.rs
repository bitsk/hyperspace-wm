// SPDX-License-Identifier: GPL-3.0-or-later
// Opaque SHM buffers may use any value for X. Compare pixel words
// through the vectorizable word reduction, without touching a producer buffer.
#[inline]
fn same_pixels(old: &[u8], new: &[u8], opaque: bool) -> bool {
    if !opaque {
        return old == new;
    }
    let mask = u32::from_ne_bytes([255, 255, 255, 0]);
    let difference = old
        .chunks_exact(4)
        .zip(new.chunks_exact(4))
        .fold(0, |acc, (a, b)| {
            acc | (u32::from_ne_bytes(a.try_into().unwrap())
                ^ u32::from_ne_bytes(b.try_into().unwrap()))
        });
    difference & mask == 0
}

/// A toolkit may invalidate its entire viewport for one edit. Compare only
/// pixels in the submitted rectangles, before handing damage to the scan owner.
pub(super) fn apply(
    dst: &mut [u8],
    width: u32,
    mut packed: &[u8],
    rects: &[[u32; 4]],
    opaque: bool,
    initialized: bool,
) -> Vec<[u32; 4]> {
    const BLOCK: usize = 64;
    let mut result: Vec<[u32; 4]> = Vec::new();
    for &[l, t, r, b] in rects {
        let row_bytes = ((r - l) * 4) as usize;
        let (patch, rest) = packed.split_at(row_bytes * (b - t) as usize);
        packed = rest;
        let mut touched = vec![false; ((r - l) as usize).div_ceil(BLOCK)];
        for top in (t..b).step_by(16) {
            let bottom = (top + 16).min(b);
            touched.fill(false);
            for y in top..bottom {
                let start = ((y * width + l) * 4) as usize;
                let pos = (y - t) as usize * row_bytes;
                let old = &mut dst[start..start + row_bytes];
                let new = &patch[pos..pos + row_bytes];
                for (n, (out, src)) in old
                    .chunks_mut(BLOCK * 4)
                    .zip(new.chunks(BLOCK * 4))
                    .enumerate()
                {
                    if initialized && !touched[n] && same_pixels(out, src, opaque) {
                        continue;
                    }
                    out.copy_from_slice(src);
                    if opaque {
                        for px in out.chunks_exact_mut(4) {
                            px[3] = 255;
                        }
                    }
                    touched[n] = true;
                }
            }
            let mut i = 0;
            while i < touched.len() {
                if !touched[i] {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < touched.len() && touched[i] {
                    i += 1;
                }
                let left = l + (start * BLOCK) as u32;
                let right = (l + (i * BLOCK) as u32).min(r);
                if let Some(last) = result
                    .last_mut()
                    .filter(|rect| rect[0] == left && rect[2] == right && rect[3] == top)
                {
                    last[3] = bottom;
                } else {
                    result.push([left, top, right, bottom]);
                }
            }
        }
    }
    result
}

#[test]
fn coarse_damage_preserves_new_rows_and_xrgb_padding() {
    let width = 256;
    let mut image = vec![255; 256 * 32 * 4];
    let mut incoming = image.clone();
    for p in incoming.chunks_exact_mut(4) {
        p[3] = 0;
    }
    let index = (20 * 256 + 140) * 4;
    incoming[index..index + 3].copy_from_slice(&[1, 7, 9]);
    let rects = [[0, 0, 256, 32]];
    assert_eq!(
        apply(&mut image, width, &incoming, &rects, true, true),
        [[128, 16, 192, 32]]
    );
    assert_eq!(image[index..index + 4], [1, 7, 9, 255]);
    assert!(apply(&mut image, width, &incoming, &rects, true, true).is_empty());
    assert_eq!(
        apply(&mut image, width, &incoming, &rects, false, false),
        rects
    );
    assert_eq!(image, incoming);
}
