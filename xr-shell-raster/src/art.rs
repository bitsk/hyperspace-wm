// SPDX-License-Identifier: GPL-3.0-or-later
//! Immutable Qingkong art crops. Insets use source pixels, including our gutter.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[derive(Deserialize)]
struct Region {
    file: String,
    rect_xyxy: [u32; 4],
}

#[derive(Deserialize)]
struct Regions {
    schema: u32,
    runtime_padding_px: u32,
    alpha_cutoff_inclusive: u8,
    icons: BTreeMap<String, Region>,
}

struct Decoded {
    width: u32,
    height: u32,
    channels: usize,
    pixels: Vec<u8>,
}

type Icons = BTreeMap<String, resvg::tiny_skia::Pixmap>;

pub fn icon(id: &str) -> Result<Option<&'static resvg::tiny_skia::Pixmap>> {
    static ICONS: OnceLock<Result<Icons>> = OnceLock::new();
    let icons = ICONS
        .get_or_init(load_icons)
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e:#}"))?;
    Ok(icons.get(id))
}
fn directories() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var_os("XR_SPATIAL_ART_DIR").filter(|p| !p.is_empty()) {
        paths.push(PathBuf::from(path));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(Path::parent) {
            paths.push(prefix.join("share/xr/art/qingkong"));
        }
    }
    paths.push(PathBuf::from("/usr/share/xr/art/qingkong"));
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

fn load_regions(path: &Path) -> Result<Regions> {
    let regions: Regions = serde_json::from_reader(BufReader::new(
        File::open(path).context("open regions.json")?,
    ))
    .context("decode regions.json")?;
    ensure!(regions.schema == 1, "unsupported art region schema");
    ensure!(regions.runtime_padding_px == 2, "expected two-pixel gutter");
    ensure!(
        regions.alpha_cutoff_inclusive == 8,
        "expected alpha cutoff 8"
    );
    Ok(regions)
}

fn decode(path: &Path) -> Result<Decoded> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info()?;
    ensure!(
        reader.info().width > 0
            && reader.info().height > 0
            && reader.info().width <= 8192
            && reader.info().height <= 8192,
        "invalid art PNG dimensions"
    );
    let mut pixels = vec![0; reader.output_buffer_size()];
    let output = reader.next_frame(&mut pixels)?;
    ensure!(
        output.bit_depth == png::BitDepth::Eight,
        "art PNG must be 8-bit"
    );
    let channels = match output.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        _ => anyhow::bail!("art PNG must be RGB or RGBA"),
    };
    pixels.truncate(output.buffer_size());
    ensure!(
        pixels.len() == output.width as usize * output.height as usize * channels,
        "invalid art PNG pixel length"
    );
    Ok(Decoded {
        width: output.width,
        height: output.height,
        channels,
        pixels,
    })
}

fn crop(image: &Decoded, region: &Region) -> Result<resvg::tiny_skia::Pixmap> {
    let [x0, y0, x1, y1] = region.rect_xyxy;
    ensure!(
        x1 > x0 && y1 > y0 && x1 <= image.width && y1 <= image.height,
        "art crop exceeds PNG bounds"
    );
    let source_width = x1 - x0;
    let source_height = y1 - y0;
    let width = source_width + 4;
    let height = source_height + 4;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height).context("allocate icon crop")?;
    let rgba = pixmap.data_mut();
    for y in 0..source_height {
        for x in 0..source_width {
            let source =
                ((y0 + y) as usize * image.width as usize + (x0 + x) as usize) * image.channels;
            let pixel = &image.pixels[source..source + image.channels];
            let alpha = if image.channels == 4 { pixel[3] } else { 255 };
            if alpha <= 8 {
                continue;
            }
            let target = ((y + 2) as usize * width as usize + (x + 2) as usize) * 4;
            for (channel, value) in pixel[..3].iter().copied().enumerate() {
                rgba[target + channel] = ((u32::from(value) * u32::from(alpha) + 127) / 255) as u8;
            }
            rgba[target + 3] = alpha;
        }
    }
    Ok(pixmap)
}

fn load_icons() -> Result<Icons> {
    use std::collections::btree_map::Entry;
    for directory in directories() {
        let manifest = directory.join("regions.json");
        if !manifest.try_exists()? {
            continue;
        }
        let regions =
            load_regions(&manifest).with_context(|| format!("load {}", manifest.display()))?;
        let mut decoded = BTreeMap::new();
        let mut icons = BTreeMap::new();
        for (name, region) in regions.icons {
            let image = match decoded.entry(region.file.clone()) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(
                    decode(&directory.join(&region.file))
                        .with_context(|| format!("decode {}", region.file))?,
                ),
            };
            icons.insert(name, crop(image, &region)?);
        }
        return Ok(icons);
    }
    // The distribution icon theme remains available without the optional Qingkong art pack.
    Ok(Icons::new())
}
