// SPDX-License-Identifier: GPL-3.0-or-later
//! Numeric version 1-L QR for the six-digit SAS. Fixed mask 0, four-module quiet zone.
pub(super) fn modules(code: &str) -> Option<[[bool; 21]; 21]> {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut data = Vec::with_capacity(208);
    let mut push = |value: usize, count| {
        for i in (0..count).rev() {
            data.push(value >> i & 1 != 0);
        }
    };
    push(1, 4);
    push(6, 10);
    for triple in code.as_bytes().chunks_exact(3) {
        push(
            triple
                .iter()
                .fold(0, |n, &b| n * 10 + usize::from(b - b'0')),
            10,
        );
    }
    push(0, 4);
    data.resize(40, false);
    let mut words: Vec<u8> = data
        .chunks_exact(8)
        .map(|bits| bits.iter().fold(0, |v, &b| (v << 1) | u8::from(b)))
        .collect();
    words.extend([0xec, 0x11].into_iter().cycle().take(19 - words.len()));
    let multiply = |mut a: u8, mut b: u8| {
        let mut product = 0;
        while b != 0 {
            if b & 1 != 0 {
                product ^= a;
            }
            let top = a & 0x80;
            a <<= 1;
            if top != 0 {
                a ^= 0x1d;
            }
            b >>= 1;
        }
        product
    };
    let mut parity = [0; 7];
    for &word in &words {
        let lead = word ^ parity[0];
        parity.rotate_left(1);
        parity[6] = 0;
        for (p, coefficient) in parity.iter_mut().zip([127, 122, 154, 164, 11, 68, 117]) {
            *p ^= multiply(lead, coefficient);
        }
    }
    words.extend(parity);
    let mut matrix = [[false; 21]; 21];
    let mut reserved = [[false; 21]; 21];
    let mut put = |x: usize, y: usize, value| {
        matrix[y][x] = value;
        reserved[y][x] = true;
    };
    for i in 0..21 {
        put(6, i, i % 2 == 0);
        put(i, 6, i % 2 == 0);
    }
    for (cx, cy) in [(3i32, 3i32), (17, 3), (3, 17)] {
        for y in (cy - 4).max(0)..=(cy + 4).min(20) {
            for x in (cx - 4).max(0)..=(cx + 4).min(20) {
                let r = (x - cx).abs().max((y - cy).abs());
                put(x as usize, y as usize, r != 2 && r != 4);
            }
        }
    }
    let format = 0x77c4u16;
    let bit = |i: usize| format >> i & 1 != 0;
    for i in 0..=5 {
        put(8, i, bit(i));
    }
    put(8, 7, bit(6));
    put(8, 8, bit(7));
    put(7, 8, bit(8));
    for i in 9..15 {
        put(14 - i, 8, bit(i));
    }
    for i in 0..8 {
        put(20 - i, 8, bit(i));
    }
    for i in 8..15 {
        put(8, 6 + i, bit(i));
    }
    put(8, 13, true);
    let mut offset = 0;
    for (stripe, right) in [20, 18, 16, 14, 12, 10, 8, 5, 3, 1].into_iter().enumerate() {
        for pos in 0..21 {
            let y = if stripe % 2 == 0 { 20 - pos } else { pos };
            for x in [right, right - 1] {
                if reserved[y][x] {
                    continue;
                }
                matrix[y][x] =
                    (words[offset / 8] >> (7 - offset % 8) & 1 != 0) ^ ((x + y) % 2 == 0);
                offset += 1;
            }
        }
    }
    debug_assert_eq!(offset, 208);
    Some(matrix)
}
