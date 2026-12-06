// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[derive(PartialEq)]
struct PaintedNode {
    appearance: Value,
    bounds: [u32; 4],
}

pub(crate) struct ShellRaster {
    palette: u64,
    logical: [u32; 2],
    raster: [u32; 2],
    nodes: Vec<PaintedNode>,
    backdrop: Option<Arc<Vec<u8>>>,
    pixels: Arc<PanelPixels>,
}

fn intersects(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn dirty_regions(old: &[PaintedNode], new: &[PaintedNode]) -> Vec<[u32; 4]> {
    let mut dirty = Vec::<[u32; 4]>::new();
    for i in 0..old.len().max(new.len()) {
        if old.get(i) == new.get(i) {
            continue;
        }
        for node in old.get(i).into_iter().chain(new.get(i)) {
            let mut r = node.bounds;
            if r[0] >= r[2] || r[1] >= r[3] {
                continue;
            }
            while let Some(j) = dirty.iter().position(|other| intersects(*other, r)) {
                let o = dirty.swap_remove(j);
                r = [
                    o[0].min(r[0]),
                    o[1].min(r[1]),
                    o[2].max(r[2]),
                    o[3].max(r[3]),
                ];
            }
            dirty.push(r);
        }
    }
    dirty
}

pub(super) fn update_shell(
    previous: Option<ShellRaster>,
    items: &[ShellPanelNode<'_>],
    palette: u64,
    logical: [u32; 2],
    [width, height]: [u32; 2],
    theme: &Theme,
    rasterize: &impl Fn(Tile<'_>, [u32; 2], [u32; 2], &Theme) -> Result<Vec<u8>>,
) -> Result<(ShellRaster, Arc<PanelPixels>, Option<Vec<[u32; 4]>>)> {
    let raster = [width, height];
    let full = [0, 0, width, height];
    let nodes: Vec<_> = items
        .iter()
        .map(|n| {
            let w = n.node;
            let [x, y, nw, nh] = n.rect;
            // Include antialiasing, centred strokes and fixed-size icon/text
            // decorations on small controls, in the panel's pixel grid.
            let pad = if matches!(w.kind.as_str(), "Slider" | "Button") && (nw < 64. || nh < 32.) {
                56.
            } else {
                n.rim.max(3.) * 0.5 + 2.
            };
            let sx = width as f32 / logical[0] as f32;
            let sy = height as f32 / logical[1] as f32;
            PaintedNode {
                bounds: [
                    ((x - pad) * sx).floor().clamp(0., width as f32) as u32,
                    ((y - pad) * sy).floor().clamp(0., height as f32) as u32,
                    ((x + nw + pad) * sx).ceil().clamp(0., width as f32) as u32,
                    ((y + nh + pad) * sy).ceil().clamp(0., height as f32) as u32,
                ],
                appearance: json!([
                    w.node_id, w.kind, w.text, w.icon_id, w.style_id, w.enabled, w.value, w.min,
                    w.max, n.rect, n.radius, n.rim, n.hovered, n.pressed
                ]),
            }
        })
        .collect();
    let previous = previous.filter(|old| old.palette == palette && old.logical == logical && old.raster == raster);
    let mut damage = previous
        .as_ref()
        .map(|old| dirty_regions(&old.nodes, &nodes));
    // A panel-sized bottom card is common to every small damage.
    // Cache it in the same premultiplied format used by the rasterizer.
    let cache_base = nodes.first().is_some_and(|n| {
        let [l, t, r, b] = n.bounds;
        nodes.len() > 1 && (r - l) * (b - t) >= width * height / 2
    });
    let backdrop = if cache_base {
        if let Some(base) = previous
            .as_ref()
            .filter(|old| old.nodes.first() == nodes.first())
            .and_then(|old| old.backdrop.as_ref())
        {
            Some(Arc::clone(base))
        } else {
            Some(Arc::new(rasterize(
                Tile::ShellPanel {
                    nodes: &items[..1],
                    region: full,
                    backdrop: None,
                },
                logical,
                raster,
                theme,
            )?))
        }
    } else {
        None
    };
    let skip = usize::from(cache_base);
    let pixels = match (previous, &mut damage) {
        (Some(old), Some(rects)) if rects.is_empty() => old.pixels,
        (Some(old), Some(rects)) => {
            let PanelPixels::Surface(backing) = old.pixels.as_ref() else {
                unreachable!()
            };
            let mut changed_rects = Vec::new();
            for &region in rects.iter() {
                let visible: Vec<_> = items
                    .iter()
                    .zip(&nodes)
                    .skip(skip)
                    .filter(|(_, n)| intersects(region, n.bounds))
                    .map(|(n, _)| n.clone())
                    .collect();
                let patch = rasterize(
                    Tile::ShellPanel {
                        nodes: &visible,
                        region,
                        backdrop: backdrop.as_ref().map(|v| v.as_slice()),
                    },
                    logical,
                    raster,
                    theme,
                )?;
                let [l, t, r, b] = region;
                let stride = ((r - l) * 4) as usize;
                let mut bytes = backing.borrow_mut();
                for (y, row) in (t..b).zip(patch.chunks_exact(stride)) {
                    let i = ((y * width + l) * 4) as usize;
                    let dst = &mut bytes[i..i + stride];
                    if dst == row {
                        continue;
                    }
                    let mut pixels = dst.chunks_exact(4).zip(row.chunks_exact(4));
                    let left = pixels.clone().position(|(a, b)| a != b).unwrap();
                    let right = pixels.rposition(|(a, b)| a != b).unwrap() + 1;
                    dst[left * 4..right * 4].copy_from_slice(&row[left * 4..right * 4]);
                    let span = [l + left as u32, y, l + right as u32, y + 1];
                    if let Some(last) = changed_rects
                        .last_mut()
                        .filter(|r: &&mut [u32; 4]| r[0] == span[0] && r[2] == span[2] && r[3] == y)
                    {
                        last[3] = y + 1;
                    } else {
                        changed_rects.push(span);
                    }
                }
            }
            *rects = changed_rects;
            if rects.is_empty() {
                old.pixels
            } else {
                Arc::new(PanelPixels::Surface(backing.clone()))
            }
        }
        _ => {
            let bytes = rasterize(
                Tile::ShellPanel {
                    nodes: &items[skip..],
                    region: full,
                    backdrop: backdrop.as_ref().map(|v| v.as_slice()),
                },
                logical,
                raster,
                theme,
            )?;
            Arc::new(PanelPixels::Surface(std::rc::Rc::new(RefCell::new(bytes))))
        }
    };
    let cache = ShellRaster {
        palette,
        logical,
        raster,
        nodes,
        backdrop,
        pixels: Arc::clone(&pixels),
    };
    Ok((cache, pixels, damage))
}
