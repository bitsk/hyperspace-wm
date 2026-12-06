// SPDX-License-Identifier: GPL-3.0-or-later
//! Dirty shell tiles are rasterized once in premultiplied RGBA and handed to the BGRA atlas.
mod art;
mod pair_qr;
use anyhow::{Context, Result, ensure};
use cosmic_text::{
    Align, Attrs, Buffer, Ellipsize, EllipsizeHeightLimit, Family, FeatureTag, FontSystem, Metrics,
    Shaping, SwashCache, Weight, Wrap,
};
use hyperspace_scene::{ShellPanelNode, Tile};
use resvg::{tiny_skia as sk, usvg};
use std::{cell::RefCell, path::Path};
use xr_component_ipc::Node;
use xr_spatial_kit::{TextStyle, Theme};

thread_local! {
    static PANEL_SCRATCH: RefCell<Option<sk::Pixmap>> = const { RefCell::new(None) };
    static FONTS: RefCell<(FontSystem, SwashCache)> = RefCell::new((FontSystem::new(), SwashCache::new()));
}

struct Canvas {
    pixels: sk::Pixmap,
    scale: sk::Transform,
}

pub fn rasterize(
    tile: Tile<'_>,
    logical: [u32; 2],
    raster: [u32; 2],
    theme: &Theme,
) -> Result<Vec<u8>> {
    ensure!(
        raster.iter().all(|n| (1..=2048).contains(n)),
        "invalid shell tile size {raster:?}"
    );
    let scale = sk::Transform::from_scale(raster[0] as f32 / logical[0] as f32, raster[1] as f32 / logical[1] as f32);
    if let Tile::ShellPanel { nodes, region, backdrop } = tile {
        // Keep the original canvas coordinates and clip extent. Translating
        // vector paths into a smaller pixmap changes tiny-skia edge coverage.
        return PANEL_SCRATCH.with_borrow_mut(|scratch| {
            let pixels = scratch.take().filter(|p| [p.width(),p.height()] == raster)
                .or_else(|| sk::Pixmap::new(raster[0],raster[1])).context("allocate panel scratch")?;
            let mut canvas = Canvas { pixels, scale };
            let [l,t,r,b] = region;
            let stride = ((r-l)*4) as usize;
            let rows = (t..b).map(|y| ((y*raster[0]+l)*4) as usize);
            for i in rows.clone() {
                let row = &mut canvas.pixels.data_mut()[i..i+stride];
                if let Some(base) = backdrop {
                    row.copy_from_slice(&base[i..i+stride]);
                    swap_rb(row);
                } else { row.fill(0); }
            }
            for n in nodes { paint_panel_node(&mut canvas, n, theme)?; }
            let mut out = Vec::with_capacity(stride*(b-t) as usize);
            for i in rows {
                out.extend_from_slice(&canvas.pixels.data()[i..i+stride]);
            }
            swap_rb(&mut out);
            *scratch = Some(canvas.pixels);
            Ok(out)
        });
    }
    let mut canvas = Canvas {
        pixels: sk::Pixmap::new(raster[0], raster[1]).context("allocate shell tile")?,
        scale,
    };
    let rect = [0., 0., logical[0] as f32, logical[1] as f32];
    match tile {
        Tile::Node(node) => paint_node(&mut canvas, node, rect, theme)?,
        Tile::ShellPanel { .. } => unreachable!(),
        Tile::Window {
            width,
            height,
            bgra,
        } => {
            let mut rgba = bgra.read().to_vec();
            swap_rb(&mut rgba);
            let size = sk::IntSize::from_wh(width, height).context("window image dimensions")?;
            let image = sk::Pixmap::from_vec(rgba, size).context("window image length")?;
            let [_, _, w, h] = rect;
            let r = 16f32.min(w * 0.5).min(h * 0.5);
            let mut path = sk::PathBuilder::new();
            path.move_to(r, 0.);
            path.line_to(w - r, 0.);
            const K: f32 = 0.5522848;
            let k = r * (1. - K);
            path.cubic_to(w - k, 0., w, k, w, r);
            path.line_to(w, h - r);
            path.cubic_to(w, h - k, w - k, h, w - r, h);
            path.line_to(r, h);
            path.cubic_to(k, h, 0., h - k, 0., h - r);
            path.line_to(0., r);
            path.cubic_to(0., k, k, 0., r, 0.);
            path.close();
            let paint = sk::Paint {
                shader: sk::Pattern::new(
                    image.as_ref(),
                    sk::SpreadMode::Pad,
                    sk::FilterQuality::Bilinear,
                    1.,
                    sk::Transform::from_scale(w / width as f32, h / height as f32),
                ),
                ..Default::default()
            };
            canvas.pixels.fill_path(
                &path.finish().context("window clip outline")?,
                &paint,
                sk::FillRule::Winding,
                canvas.scale,
                None,
            );
        }
        Tile::CoverOutline => {
            let radius = theme.radius("cover") - 1.5;
            let outline = rounded_path([1.5, 1.5, rect[2] - 3., rect[3] - 3.], radius)?;
            let mut paint = sk::Paint::default();
            paint.set_color(sk::Color::WHITE);
            canvas.pixels.stroke_path(
                &outline,
                &paint,
                &sk::Stroke {
                    width: 3.,
                    ..Default::default()
                },
                canvas.scale,
                None,
            );
        }
        Tile::Transparent => {}
        Tile::Resize { left } => {
            let d = if left {
                "M4 2V14Q4 20 10 20H22"
            } else {
                "M20 2V14Q20 20 14 20H2"
            };
            let svg = format!(
                r#"<g stroke="white" fill="none" stroke-linecap="round"><path d="{d}" stroke-width="7" opacity=".06"/><path d="{d}" stroke-width="4" opacity=".14"/><path d="{d}" stroke-width="2" opacity=".65"/></g>"#
            );
            canvas.vector([0., 0., 24., 24.], [24, 24], &svg)?;
        }
        Tile::Icon(id) => {
            ensure!(
                canvas.symbolic([5., 5., 22., 22.], id, theme.colour("foreground"))?,
                "unrecognized shell control {id}"
            );
        }
    }
    let mut pixels = canvas.pixels.take();
    swap_rb(&mut pixels);
    Ok(pixels)
}

fn swap_rb(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

impl Canvas {
    fn transform(&self, rect: [f32; 4], width: f32, height: f32) -> sk::Transform {
        self.scale.pre_concat(sk::Transform::from_row(
            rect[2] / width,
            0.,
            0.,
            rect[3] / height,
            rect[0],
            rect[1],
        ))
    }
    fn svg(&mut self, rect: [f32; 4], tree: &usvg::Tree) {
        let ts = self.transform(rect, tree.size().width(), tree.size().height());
        resvg::render(tree, ts, &mut self.pixels.as_mut());
    }
    fn vector(&mut self, rect: [f32; 4], size: [u32; 2], body: &str) -> Result<()> {
        let doc = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}">{body}</svg>"#,
            size[0], size[1]
        );
        self.svg(
            rect,
            &usvg::Tree::from_str(&doc, &usvg::Options::default()).context("parse shell symbol")?,
        );
        Ok(())
    }
    fn text(&mut self, rect: [f32; 4], text: &str, ink: [f32; 4], size: f32) {
        self.layout_text(rect, text, ink, size, 400, false, "Noto Sans CJK SC", false);
    }
    fn text_token(
        &mut self,
        rect: [f32; 4],
        text: &str,
        ink: [f32; 4],
        theme: &Theme,
        name: &str,
        center: bool,
    ) {
        let default = TextStyle {
            size: theme.font_size,
            weight: 500,
            tabular_numbers: false,
            centered: false,
        };
        let style = theme.typography.get(name).unwrap_or(&default);
        let family = theme
            .font_families
            .first()
            .map(String::as_str)
            .unwrap_or("sans-serif");
        self.layout_text(
            rect,
            text,
            ink,
            style.size,
            style.weight as u16,
            center || style.centered,
            family,
            style.tabular_numbers,
        );
    }
    fn layout_text(
        &mut self,
        rect: [f32; 4],
        text: &str,
        ink: [f32; 4],
        size: f32,
        weight: u16,
        center: bool,
        family: &str,
        tabular: bool,
    ) {
        let [x, y, w, h] = rect;
        let [x, y, w, h] = [
            x * self.scale.sx,
            y * self.scale.sy,
            w * self.scale.sx,
            h * self.scale.sy,
        ];
        let px = size * self.scale.sy;
        let line = px * 1.25;
        let [r, g, b, a] = ink.map(|c| (255. * c).round() as u8);
        FONTS.with_borrow_mut(|(fonts, cache)| {
            let mut buffer = Buffer::new_empty(Metrics::new(px, line));
            buffer.set_size(Some(w), Some(line));
            buffer.set_wrap(Wrap::None);
            buffer.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
            let mut attrs = Attrs::new()
                .family(Family::Name(family))
                .weight(Weight(weight));
            if tabular {
                for tag in [b"tnum", b"lnum"] {
                    attrs.font_features.set(FeatureTag::new(tag), 1);
                }
            }
            let text = text.replace(['\r', '\n', '\0'], " ");
            buffer.set_text(
                &text,
                &attrs,
                Shaping::Advanced,
                Some(if center { Align::Center } else { Align::Left }),
            );
            let stride = self.pixels.width() as usize;
            let left = x.max(0.).ceil() as i32;
            let top = y.max(0.).ceil() as i32;
            let right = (x + w).min(self.pixels.width() as f32).ceil() as i32;
            let bottom = (y + h).min(self.pixels.height() as f32).ceil() as i32;
            let baseline_offset = (y + (h - line) * 0.5).round() as i32;
            buffer.draw(
                fonts,
                cache,
                cosmic_text::Color::rgba(r, g, b, a),
                |gx, gy, _, _, c| {
                    let (gx, gy) = (x.round() as i32 + gx, baseline_offset + gy);
                    if gx < left || gx >= right || gy < top || gy >= bottom {
                        return;
                    }
                    let at = (gy as usize * stride + gx as usize) * 4;
                    let dst = &mut self.pixels.data_mut()[at..at + 4];
                    let alpha = u32::from(c.a());
                    for (dst, src) in dst.iter_mut().zip([c.r(), c.g(), c.b(), 255]) {
                        *dst = ((u32::from(src) * alpha + u32::from(*dst) * (255 - alpha) + 127)
                            / 255) as u8;
                    }
                },
            );
        });
    }
    fn image(&mut self, rect: [f32; 4], image: sk::PixmapRef<'_>) {
        let transform = self.transform(rect, image.width() as f32, image.height() as f32);
        self.pixels.draw_pixmap(
            0,
            0,
            image,
            &sk::PixmapPaint {
                quality: sk::FilterQuality::Bilinear,
                ..Default::default()
            },
            transform,
            None,
        );
    }
    fn icon(&mut self, rect: [f32; 4], id: &str, ink: [f32; 4]) -> Result<bool> {
        if let Some(code) = id.strip_prefix("lumen-pair-") {
            let Some(modules) = pair_qr::modules(code) else { return Ok(false) };
            let mut qr = sk::Pixmap::new(116, 116).context("pairing QR dimensions")?;
            qr.fill(sk::Color::WHITE);
            let mut paint = sk::Paint::default();
            paint.set_color(sk::Color::BLACK);
            for (y, row) in modules.iter().enumerate() {
                for (x, dark) in row.iter().enumerate() {
                    if *dark {
                        let cell = sk::Rect::from_xywh((16 + x * 4) as f32, (16 + y * 4) as f32, 4., 4.).unwrap();
                        qr.fill_rect(cell, &paint, sk::Transform::identity(), None);
                    }
                }
            }
            self.image(rect, qr.as_ref());
            return Ok(true);
        }
        if let Some(hash) = id.strip_prefix("xr-rvab-") {
            let Some(data) = android_icon(hash)? else { return Ok(false) };
            let Ok(image) = sk::Pixmap::decode_png(&data) else { return Ok(false) };
            self.image(rect, image.as_ref());
            return Ok(true);
        }
        if self.symbolic(rect, id, ink)? {
            return Ok(true);
        }
        if let Some(bitmap) = art::icon(id)? {
            self.image(rect, bitmap.as_ref());
            return Ok(true);
        }
        let Some(path) = icon_path(id)? else {
            return Ok(false);
        };
        let data = std::fs::read(&path).with_context(|| format!("read icon {}", path.display()))?;
        if path.extension().is_some_and(|e| e == "svg") {
            let mut options = usvg::Options {
                resources_dir: path.parent().map(Path::to_path_buf),
                ..Default::default()
            };
            if id.ends_with("symbolic")
                || [
                    "window-close",
                    "window-minimize",
                    "go-next",
                    "go-previous",
                    "preferences-system",
                    "view-app-grid",
                ]
                .contains(&id)
            {
                let [r,g,b,_] = ink.map(|v| (255. * v).round() as u8);
                let fill = if id.starts_with("xr-") { "" } else { "path {fill:currentColor}" };
                options.style_sheet = Some(format!("svg {{color:#{r:02x}{g:02x}{b:02x}}} {fill}"));
            }
            let tree = usvg::Tree::from_data(&data, &options)
                .with_context(|| format!("decode SVG icon {}", path.display()))?;
            self.svg(rect, &tree);
        } else {
            let image = sk::Pixmap::decode_png(&data)
                .with_context(|| format!("decode PNG icon {}", path.display()))?;
            self.image(rect, image.as_ref());
        }
        Ok(true)
    }
    fn symbolic(&mut self, rect: [f32; 4], id: &str, ink: [f32; 4]) -> Result<bool> {
        let Some(name) = id.strip_prefix("ukui-xr-") else {
            return Ok(false);
        };
        let [r, g, b, a] = ink.map(|v| (v * 255.).round() as u8);
        let colour = format!("#{r:02x}{g:02x}{b:02x}");
        let mut size = [32, 32];
        let dynamic;
        let shape = match name {
            "launcher" | "more" => {
                let mut circles = String::new();
                for &y in if name == "more" {
                    &[16][..]
                } else {
                    &[8, 16, 24][..]
                } {
                    for x in [8, 16, 24] {
                        circles.push_str(&format!(r#"<circle cx="{x}" cy="{y}" r="1.9" fill="currentColor" stroke="none"/>"#));
                    }
                }
                dynamic = circles;
                &dynamic
            }
            "network" | "network-offline" => {
                let slash = if name == "network-offline" {
                    r#"<path d="M4 5L28 29"/>"#
                } else {
                    ""
                };
                dynamic = format!(
                    r#"<path d="M11.05 22.05a7 7 0 0 1 9.9 0 M6.81 17.81a13 13 0 0 1 18.38 0 M2.56 13.56a19 19 0 0 1 26.88 0"/><circle cx="16" cy="27" r="1.7" fill="currentColor" stroke="none"/>{slash}"#
                );
                &dynamic
            }
            "wired" => {
                r#"<rect x="4" y="5" width="24" height="17" rx="2"/><path d="M16 22v6m-6 0h12"/>"#
            }
            "audio" | "audio-muted" => {
                let d = if name == "audio" {
                    "M21.18 11.70a6 6 0 0 1 0 8.60 M24.66 8.11a11 11 0 0 1 0 15.78"
                } else {
                    "M23 12l6 8m0-8-6 8"
                };
                dynamic = format!(
                    r#"<path d="M4 12h6l7-6v20l-7-6H4Z" fill="currentColor" stroke="none"/><path d="{d}"/>"#
                );
                &dynamic
            }
            "status-settings" => {
                let mut d = String::from("M");
                for i in 0..32 {
                    let a = i as f32 * std::f32::consts::TAU / 32.;
                    let r = if i % 4 == 0 || i % 4 == 3 { 12.5 } else { 10. };
                    d.push_str(&format!(
                        "{:.2},{:.2} ",
                        16. + r * a.cos(),
                        16. + r * a.sin()
                    ));
                }
                dynamic = format!(r#"<path d="{d}Z"/><circle cx="16" cy="16" r="4.4"/>"#);
                &dynamic
            }
            "weather-unavailable" => {
                r#"<path d="M8 24C0 24 1 14 8 14C8 3 25 3 25 15C33 15 32 24 25 24ZM12 28h9"/>"#
            }
            "close" => r#"<path d="M10 10l12 12m0-12L10 22"/>"#,
            "minimize" => r#"<path d="M9 17h14"/>"#,
            "curve" => r#"<path d="M8 8q8 5 16 0v16q-8-5-16 0Z"/>"#,
            _ => {
                let Some(battery) = name.strip_prefix("battery-") else {
                    return Ok(false);
                };
                let (level, badge) = battery.split_once('-').unwrap_or((battery, ""));
                let level = match level {
                    "unknown" => 0,
                    n => match n.parse::<u8>() {
                        Ok(v @ 0..=100) => v,
                        _ => return Ok(false),
                    },
                };
                let badge = match badge {
                    "" => "",
                    "charging" => r#"<path d="M38.5 8l-4.5 8h4.5l-4 8"/>"#,
                    "fast-charging" => r#"<path d="M35 8l-4.5 8H35l-4 8M42.5 8 38 16h4.5l-4 8"/>"#,
                    "plugged" => {
                        r#"<path d="M34 8v4m6-4v4m-8 0h10m-9 0v4c0 5 8 5 8 0v-4m-4 8v4"/>"#
                    }
                    _ => return Ok(false),
                };
                size = [44, 32];
                let x = if badge.is_empty() { 9 } else { 2 };
                let w = 16. * f32::from(level) / 100.;
                dynamic = format!(
                    r#"<g transform="translate({x} 0)"><rect y="8" width="22" height="16" rx="3"/><path d="M24 13v6"/><rect x="3" y="11" width="{w}" height="10" rx="1" fill="currentColor" stroke="none"/></g>{badge}"#
                );
                &dynamic
            }
        };
        self.vector(rect,size,&format!(r#"<g color="{colour}" opacity="{}" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round">{shape}</g>"#,f32::from(a)/255.))?;
        Ok(true)
    }
}

fn rounded_path([x,y,width,height]: [f32;4], radius: f32) -> Result<sk::Path> {
        let radius = radius.clamp(0., width.min(height) * 0.5);
        let arc = 0.5522848 * radius;
        let (right, bottom) = (x + width, y + height);
        let mut path = sk::PathBuilder::new();
        path.move_to(x + radius, y);
        path.line_to(right - radius, y);
        path.cubic_to(
            right - radius + arc,
            y,
            right,
            y + radius - arc,
            right,
            y + radius,
        );
        path.line_to(right, bottom - radius);
        path.cubic_to(
            right,
            bottom - radius + arc,
            right - radius + arc,
            bottom,
            right - radius,
            bottom,
        );
        path.line_to(x + radius, bottom);
        path.cubic_to(
            x + radius - arc,
            bottom,
            x,
            bottom - radius + arc,
            x,
            bottom - radius,
        );
        path.line_to(x, y + radius);
        path.cubic_to(x, y + radius - arc, x + radius - arc, y, x + radius, y);
        path.close();
        path.finish().context("shell panel node outline")
}

fn paint_panel_node(canvas: &mut Canvas, item: &ShellPanelNode<'_>, theme: &Theme) -> Result<()> {
    let [x, y, width, height] = item.rect;
    if matches!(item.node.kind.as_str(), "Card" | "Button" | "Slider") {
        let mut colour = theme.colour(&item.node.style_id);
        let secondary = matches!(item.node.style_id.as_str(), "button.secondary" | "dock.pill" | "tile.surface");
        let key = matches!(item.node.style_id.as_str(), "keyboard.key" | "keyboard.active");
        if (key || secondary) && (item.hovered || item.pressed) {
            let tint = theme.colour("accent");
            let weight = if item.pressed { 0.18 } else { 0.10 };
            for (channel, toward) in colour[..3].iter_mut().zip(tint) {
                *channel += (toward - *channel) * weight;
            }
        }
        let control_feedback = item.node.kind == "Button"
            && matches!(
                item.node.style_id.as_str(),
                "tile.surface"
                    | "tile.active"
                    | "app.cell"
                    | "dock.pill"
                    | "dock.pill-on"
                    | "cover.surface"
                    | "cover.selected"
            );
        if control_feedback && (item.hovered || item.pressed) && item.node.style_id != "app.cell" {
            let target = theme.colour(if item.pressed {
                "tile.active"
            } else {
                "tile.hover"
            });
            for (channel, toward) in colour[..3].iter_mut().zip(target) {
                *channel += (toward - *channel) * 0.64;
            }
        }
        let [r, g, b, mut a] = colour;
        let path = rounded_path(item.rect, item.radius)?;
        if item.pressed {
            a += (1. - a) * 0.25;
        } else if item.hovered {
            a += (1. - a) * 0.12;
        }
        let mut paint = sk::Paint::default();
        paint.set_color(sk::Color::from_rgba(r, g, b, a).context("shell panel node colour")?);
        canvas
            .pixels
            .fill_path(&path, &paint, sk::FillRule::Winding, canvas.scale, None);
        let protected = item.node.style_id == "protected.panel";
        let control = item.node.kind == "Button" && item.node.style_id.starts_with("agent.");
        if item.rim > 0. || protected || control || secondary {
            let [r, g, b, _] = theme.colour("text.primary");
            paint.set_color(if key || secondary {
                let token = if item.node.style_id == "keyboard.active" { "on_accent" }
                    else if item.hovered || item.pressed { "accent" } else { "text.primary" };
                let [r, g, b, _] = theme.colour(token);
                let alpha = if item.hovered || item.pressed { 1. } else { 0.42 };
                sk::Color::from_rgba(r, g, b, alpha).context("keyboard outline")?
            } else if control_feedback && (item.hovered || item.pressed) {
                sk::Color::from_rgba(r, g, b, 0.58).context("spatial highlight")?
            } else if protected {
                sk::Color::from_rgba(r, g, b, 0.72).context("protected outline")?
            } else if control { sk::Color::from_rgba(r,g,b,0.32).context("control outline")? } else { sk::Color::from_rgba8(255, 255, 255, 40) });
            let stroke = sk::Stroke {
                width: if secondary { 1. } else if control_feedback && item.hovered {
                    2.
                } else if protected {
                    3.
                } else if control {
                    1.5
                } else {
                    item.rim
                },
                ..Default::default()
            };
            canvas
                .pixels
                .stroke_path(&path, &paint, &stroke, canvas.scale, None);
        }
        if item.node.kind == "Slider"
            && !matches!(
                item.node.style_id.as_str(),
                "agent.slider" | "slider.capsule"
            )
        {
            let fraction = ((item.node.value - item.node.min)
                / (item.node.max - item.node.min).max(0.0001))
            .clamp(0., 1.);
            if let Some(track) = sk::Rect::from_xywh(
                x + 38.,
                y + height * 0.5 - 1.,
                (width - 50.).max(0.) * fraction,
                2.,
            ) {
                paint.set_color(sk::Color::from_rgba8(255, 255, 255, 168));
                canvas.pixels.fill_rect(track, &paint, canvas.scale, None);
            }
        }
    }
    paint_node(canvas, item.node, item.rect, theme)
}

fn paint_node(canvas: &mut Canvas, node: &Node, rect: [f32; 4], theme: &Theme) -> Result<()> {
    let [x, y, w, h] = rect;
    let primary = theme.colour("text.primary");
    let secondary = theme.colour("text.secondary");
    let ink = if matches!(node.style_id.as_str(), "button.primary" | "keyboard.active") { theme.colour("on_accent") }
        else if node.enabled { primary } else { secondary };
    match node.kind.as_str() {
        "Button" => {
            let app_icon = ["dock.app-icon", "dock.active-icon"].contains(&node.style_id.as_str());
            let status_icon = node.style_id == "dock.status-icon";
            let key = matches!(node.style_id.as_str(), "keyboard.key" | "keyboard.active");
            let has_icon = !node.icon_id.is_empty();
            let icon_size = (h - if app_icon { 4. } else { 8. })
                .min(if app_icon {
                    52.
                } else if status_icon {
                    36.
                } else {
                    32.
                })
                .max(16.);
            let icon_x = if node.text.is_empty() {
                x + (w - icon_size) / 2.
            } else {
                x + 10.
            };
            if has_icon
                && !canvas.icon(
                    [icon_x, y + (h - icon_size) / 2., icon_size, icon_size],
                    &node.icon_id, ink,
                )?
            {
                canvas.text([icon_x, y + (h - 26.) / 2., icon_size, 28.], "◈", ink, 24.);
            }
            let left = if has_icon && !node.text.is_empty() {
                icon_size + 18.
            } else {
                10.
            };
            if matches!(node.style_id.as_str(), "agent.switch-on" | "agent.switch-off") {
                let on = node.style_id == "agent.switch-on";
                let colour = if on { "#327fb3" } else { "#617184" };
                let knob = if on { 27 } else { 10 };
                canvas.vector([x + w - 55., y + (h-22.)/2., 40., 22.], [40,22],
                    &format!(r##"<rect x="1" y="1" width="37" height="20" rx="10" fill="{colour}"/><circle cx="{knob}" cy="11" r="7" fill="#f7faff"/>"##))?;
            }
            if !node.text.is_empty() {
                canvas.text_token(
                    if key {
                        [x + 4., y + (h - 36.).max(0.) * 0.5, w - 8., h.min(36.)]
                    } else {
                        [x + left, y, (w - left - 8.).max(1.), h]
                    },
                    &node.text,
                    ink,
                    theme,
                    if key { "key" } else { "button" },
                    key,
                );
            }
        }
        "Slider" if node.style_id == "slider.capsule" => {
            let fraction = ((node.value - node.min) / (node.max - node.min)).clamp(0., 1.);
            for (length, style) in [(w, "tile.active"), (w * fraction, "slider.fill")] {
                if length <= 0. {
                    continue;
                }
                let path = rounded_path([x, y, length, h], h * 0.5)?;
                let [r, g, b, a] = theme.colour(style);
                let mut paint = sk::Paint::default();
                paint.set_color(sk::Color::from_rgba(r, g, b, a).context("volume capsule colour")?);
                canvas
                    .pixels
                    .fill_path(&path, &paint, sk::FillRule::Winding, canvas.scale, None);
            }
        }
        "Slider" if node.style_id == "agent.slider" => {
            let track = [x + 10., y + h - 10., (w - 20.).max(0.), 3.];
            let fraction = ((node.value - node.min) / (node.max - node.min)).clamp(0., 1.);
            canvas.text_token(
                [x + 10., y, w - 20., h - 12.],
                &node.text,
                primary,
                theme,
                "agent.text",
                false,
            );
            if let Some(rect) = sk::Rect::from_xywh(track[0], track[1], track[2], track[3]) {
                let mut paint = sk::Paint::default();
                paint.set_color(sk::Color::from_rgba8(155, 174, 198, 255));
                canvas.pixels.fill_rect(rect, &paint, canvas.scale, None);
                if let Some(fill) =
                    sk::Rect::from_xywh(track[0], track[1], track[2] * fraction, track[3])
                {
                    paint.set_color(sk::Color::from_rgba8(35, 48, 71, 255));
                    canvas.pixels.fill_rect(fill, &paint, canvas.scale, None);
                }
            }
        }
        "Slider" => {
            canvas.vector([x+7., y+(h-22.)/2.,22.,22.],[22,22],r#"<path d="M2 7h4l6-4v16l-6-4H2Z" fill="white"/><path d="M14.64 8a4 4 0 0 1 0 6M16.62 5.74a7 7 0 0 1 0 10.52" stroke="white" stroke-width="1.7" fill="none"/>"#)?;
        }
        "Text" => {
            let token = match node.style_id.as_str() {
                s if theme.typography.contains_key(s) => s,
                _ if node.node_id.contains("title") => "title",
                _ => "body",
            };
            canvas.text_token(
                rect,
                &node.text,
                if ["text.secondary", "taskbar.caption"].contains(&node.style_id.as_str()) {
                    secondary
                } else {
                    primary
                },
                theme,
                token,
                false,
            );
        }
        "Icon" if node.style_id == "app.art" => {
            let width = (w * canvas.scale.sx).round().clamp(1., 2048.) as u32;
            let height = (h * canvas.scale.sy).round().clamp(1., 2048.) as u32;
            let mut slot = Canvas {
                pixels: sk::Pixmap::new(width, height).context("allocate application icon")?,
                scale: sk::Transform::from_scale(width as f32 / w, height as f32 / h),
            };
            if !slot.icon([0., 0., w, h], &node.icon_id, ink)? {
                slot.symbolic(
                    [w * 0.25, h * 0.25, w * 0.5, h * 0.5],
                    "ukui-xr-launcher",
                    ink,
                )?;
            }
            let paint = sk::Paint {
                shader: sk::Pattern::new(
                    slot.pixels.as_ref(),
                    sk::SpreadMode::Pad,
                    sk::FilterQuality::Bilinear,
                    1.,
                    sk::Transform::from_row(w / width as f32, 0., 0., h / height as f32, x, y),
                ),
                ..Default::default()
            };
            let outline = rounded_path(rect, theme.radius("icon-slot"))?;
            canvas
                .pixels
                .fill_path(&outline, &paint, sk::FillRule::Winding, canvas.scale, None);
        }
        "Icon" if node.style_id == "agent.cover" => {
            let preset = xr_component_ipc::AetherPreset::ALL
                .into_iter()
                .find(|preset| preset.id() == node.icon_id)
                .context("unregistered Aether cover")?;
            let data = std::fs::read(preset.cover_path()).context("read installed Aether cover")?;
            let image =
                sk::Pixmap::decode_png(&data).context("decode installed Aether cover PNG")?;
            canvas.image(rect, image.as_ref());
        }
        "Icon" => {
            if !canvas.icon(rect, &node.icon_id, ink)? {
                canvas.text(rect, "◈", primary, 24.);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Open every component relative to its verified directory descriptor. An
/// atomic catalogue replacement or disconnect may retire the icon at any time.
fn android_icon(hash: &str) -> Result<Option<Vec<u8>>> {
    use std::{ffi::CString, fs::File, io::{ErrorKind, Read}, os::fd::{AsRawFd, FromRawFd},
              os::unix::fs::{MetadataExt, OpenOptionsExt}};
    const LIMIT: u64 = 512 * 1024;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Ok(None);
    }
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else { return Ok(None) };
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let mut file = File::options().read(true).custom_flags(flags).open(runtime)?;
    let uid = unsafe {libc::geteuid()};
    let filename = format!("{hash}.png");
    for (name, directory) in [("xr-synapse",true),("android-apps",true),(filename.as_str(),false)] {
        let meta = file.metadata()?;
        if meta.uid() != uid || meta.mode() & 0o077 != 0 { return Ok(None); }
        let name = CString::new(name)?;
        let fd = unsafe {libc::openat(file.as_raw_fd(),name.as_ptr(),libc::O_RDONLY | libc::O_CLOEXEC |
            libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory {libc::O_DIRECTORY} else {0})};
        if fd < 0 {
            let err=std::io::Error::last_os_error();
            if err.kind()==ErrorKind::NotFound || matches!(err.raw_os_error(),Some(libc::ELOOP | libc::ENOTDIR)) {
                return Ok(None);
            }
            return Err(err.into());
        }
        file=unsafe {File::from_raw_fd(fd)};
    }
    let meta=file.metadata()?;
    if !meta.is_file() || meta.uid()!=uid || meta.mode() & 0o077 != 0 || meta.len()>LIMIT {
        return Ok(None);
    }
    let mut data=Vec::new();
    file.take(LIMIT+1).read_to_end(&mut data)?;
    if data.len()<33 || data.len() as u64>LIMIT || &data[..16]!=b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" {
        return Ok(None);
    }
    if data[16..24].chunks_exact(4).any(|b| !(1..=1024).contains(&u32::from_be_bytes(b.try_into().unwrap()))) {
        return Ok(None);
    }
    Ok(Some(data))
}

fn icon_path(name: &str) -> Result<Option<std::path::PathBuf>> {
    use std::{
        collections::BTreeMap,
        path::PathBuf,
        sync::{Mutex, OnceLock},
    };
    static CACHE: OnceLock<Mutex<BTreeMap<String, Option<PathBuf>>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .map_err(|_| anyhow::anyhow!("icon path cache poisoned"))?;
    if let Some(path) = cache.get(name) {
        return Ok(path.clone());
    }
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
    {
        return Ok(None);
    }
    let base = std::path::Path::new("/usr/share/icons");
    let mut themes = Vec::new();
    if let Ok(theme) = std::env::var("XR_ICON_THEME") {
        if !theme.contains('/') {
            themes.push(theme);
        }
    }
    if base.try_exists()? {
        for item in std::fs::read_dir(base)? {
            let n = item?.file_name().to_string_lossy().into_owned();
            if n.to_ascii_lowercase().contains("ukui") || n.to_ascii_lowercase().contains("kylin") {
                themes.push(n);
            }
        }
    }
    themes.extend(
        ["hicolor", "Adwaita", "breeze"]
            .iter()
            .map(|s| s.to_string()),
    );
    let mut found = None;
    'search: for theme in themes {
        for size in [
            "scalable", "256x256", "128x128", "64x64", "48x48", "32x32", "symbolic",
        ] {
            for context in [
                "apps",
                "places",
                "actions",
                "status",
                "devices",
                "categories",
                "mimetypes",
            ] {
                for extension in ["svg", "png"] {
                    for id in [name.to_string(), format!("{name}-symbolic")] {
                        let p = base
                            .join(&theme)
                            .join(size)
                            .join(context)
                            .join(format!("{id}.{extension}"));
                        if p.try_exists()? && p.is_file() {
                            found = Some(p);
                            break 'search;
                        }
                    }
                }
            }
        }
    }
    if found.is_none() {
        for ext in ["svg", "png"] {
            let p = std::path::Path::new("/usr/share/pixmaps").join(format!("{name}.{ext}"));
            if p.try_exists()? && p.is_file() {
                found = Some(p);
                break;
            }
        }
    }
    if let Some(path) = &found {
        println!("XR_ICON_RESOURCE id={name} path={}", path.display());
    }
    cache.insert(name.into(), found.clone());
    Ok(found)
}

#[test]
fn atlas_preserves_premultiplied_channels() {
    let mut canvas = Canvas {
        pixels: sk::Pixmap::new(3, 1).unwrap(),
        scale: sk::Transform::identity(),
    };
    canvas.vector([0.,0.,3.,1.],[3,1], r#"<rect width="1" height="1" fill="red" opacity="0.5"/><rect x="1" width="1" height="1" fill="blue"/>"#).unwrap();
    let mut pixels = canvas.pixels.take();
    swap_rb(&mut pixels);
    assert_eq!(pixels, [0, 0, 128, 128, 255, 0, 0, 255, 0, 0, 0, 0]);
}

#[test]
fn damaged_panel_matches_full_raster_with_overlapping_text_and_slider() {
    let nodes = [("Card", "card"), ("Button", "button.secondary"), ("Slider", "slider.capsule")]
        .map(|(kind, style)| serde_json::from_value::<Node>(serde_json::json!({
            "node_id": kind, "kind": kind, "style_id": style, "text": "Office 42",
            "value": 0.4, "max": 1.0
        })).unwrap());
    let items: Vec<_> = nodes.iter().zip([[0.,0.,270.,160.],[52.5,38.,117.,45.],[141.,73.5,106.,19.]])
        .map(|(node,rect)| ShellPanelNode { depth: 0.,node,rect,radius: 9.,rim: 1.,hovered: true,pressed: false }).collect();
    let theme = Theme::default();
    let logical = [270,160];
    let raster = [401,238];
    let draw = |region| rasterize(Tile::ShellPanel {nodes:&items,region, backdrop: None}, logical, raster, &theme).unwrap();
    let complete = draw([0,0,raster[0],raster[1]]);
    for [l,t,r,b] in [[42,28,298,145],[98,75,164,110],[202,91,363,136]] {
        let patch = draw([l,t,r,b]);
        for (y,row) in (t..b).zip(patch.chunks_exact(((r-l)*4) as usize)) {
            let i=((y*raster[0]+l)*4) as usize;
            assert_eq!(row.iter().zip(&complete[i..i+row.len()]).position(|(a,b)| a!=b),None,"mismatch in row {y} of {l},{t}");
        }
    }
}
