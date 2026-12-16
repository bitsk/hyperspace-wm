// SPDX-License-Identifier: GPL-3.0-or-later
//! Private stdin controls the simulated seat. The agent only receives the WM socket.
use anyhow::{Context, Result, ensure};
use hyperspace_wm::desktop::Desktop;
use serde_json::json;
use std::{
    io::{self, BufRead},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use xr_component_ipc::{AetherPreset, AetherTheme};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let socket = PathBuf::from(args.next().context("expected private desktop socket")?);
    ensure!(!socket.exists(), "socket already exists");
    let mut wm = Desktop::new(&socket, false)?;
    let eye = [0., 1.6, 0.];
    let orientation = [0., 0., 0., 1.];
    let mut fov = 50.0_f32;
    wm.configure_aether(
        AetherTheme::Official {
            id: AetherPreset::Qingkong,
        },
        &AetherPreset::ALL,
        true,
    )?;
    wm.attach_trusted_controller_seat();
    wm.set_xr_focus(true);
    wm.set_ui_anchor(Some([0.; 3]));
    wm.observe_horizon_head(eye, orientation);
    let mode = args.next().unwrap_or_default();
    if mode == "direct-panels" {
        wm.use_direct_shell_panels();
        wm.synchronize_appearance_with_scan();
    }
    if mode != "no-view" {
        wm.observe_view_bounds([-fov, fov])?;
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    println!("ready");
    let mut timings: Option<Vec<u64>> = None;
    let mut selection_panel = None;
    let mut selection_raster_changes = 0u64;
    loop {
        let started = Instant::now();
        wm.tick()?;
        wm.observe_horizon_head(eye, orientation);
        wm.animate(0.005);
        if let Some((panels, _)) = wm.panels(xr_shell_raster::rasterize, false)? {
            for panel in panels.iter().filter(|p| p.id.starts_with("shell-panel:") && p.id.ends_with(":control-space")) {
                if selection_panel.as_ref().is_none_or(|old| !std::sync::Arc::ptr_eq(old, &panel.bgra)) {
                    selection_panel = Some(std::sync::Arc::clone(&panel.bgra));
                    selection_raster_changes += 1;
                }
            }
        }
        if let Some(samples) = &mut timings {
            samples.push(started.elapsed().as_micros() as u64);
        }
        match rx.try_recv() {
            Ok(line) => {
                let line = line?;
                match line.as_str() {
                    "back" => wm.controller_back()?,
                    "esc-down" => wm.host_key(1, true)?,
                    "esc-up" => wm.host_key(1, false)?,
                    "start-timing" => {
                        timings = Some(Vec::new());
                        println!("ok");
                    }
                    "finish-timing" => {
                        let mut samples = timings.take().context("no timing interval")?;
                        samples.sort_unstable();
                        let n = samples.len();
                        ensure!(n > 0, "empty timing interval");
                        println!(
                            "{}",
                            json!({
                                "iterations": n,
                                "p95_us": samples[(n * 95).div_ceil(100) - 1],
                                "peak_us": samples[n - 1],
                                "over_90hz_budget": samples.iter().filter(|&&t| t > 11_111).count()
                            })
                        );
                    }
                    "settle" if mode == "direct-panels" => {
                        wm.finish_aether_transition(wm.aether_revision());
                        println!("ok");
                    }
                    "layout" => {
                        let mut items = Vec::new();
                        loop {
                            let page = wm.layout(items.len(), 32);
                            items.extend(
                                page["items"]
                                    .as_array()
                                    .context("layout page")?
                                    .iter()
                                    .cloned(),
                            );
                            if items.len()
                                >= page["total"].as_u64().context("layout count")? as usize
                            {
                                break;
                            }
                        }
                        println!("{}", json!({"eye":eye, "items":items}));
                    }
                    "state" => {
                        let snapshot = wm.snapshot();
                        let eyes = [-0.032, 0.032].map(|x| xr_agent_avatar::Eye {
                            position: [x, 1.6, 0.],
                            orientation,
                            fov: [-fov, fov, fov, -fov].map(f32::to_radians),
                        });
                        let companion =
                            wm.agent_companion(eyes).0.map(|p| format!("{:?}", p.model));
                        let windows: Vec<_> = snapshot["windows"]
                            .as_array()
                            .context("no window list")?
                            .iter()
                            .map(|w| {
                                json!([
                                    w["surface_id"],
                                    w["position_m"],
                                    w["size_m"],
                                    w["last_frame_id"]
                                ])
                            })
                            .collect();
                        println!(
                            "{}",
                            json!({"theme":wm.aether_theme().map(AetherTheme::id),"windows":windows,"stats":snapshot["stats"],"companion":companion,
                            "selection_raster_changes":selection_raster_changes,
                            "managed":wm.panel_poses().into_iter()
                                .filter(|p| p.id.starts_with("shell-panel:"))
                                .map(|p| json!([p.id, p.frame.position, p.frame.size])).collect::<Vec<_>>(),
                            "selection_marker":wm.panel_poses().into_iter().find(|p|p.id.starts_with("aether-selection:")).map(|p|p.id),
                            "peers":snapshot["components"].as_array().context("no peer list")?.len(),
                            "fds":std::fs::read_dir("/proc/self/fd")?.count()})
                        );
                    }
                    "wide" | "narrow" => {
                        fov = if line == "wide" { 50. } else { 20. };
                        wm.observe_view_bounds([-fov, fov])?;
                        println!("ok");
                    }
                    "quit" => break,
                    _ => {
                        let (phase, suffix) =
                            line.split_once(' ').context("expected fixture command")?;
                        ensure!(matches!(phase, "aim" | "click" | "tap"), "invalid fixture action");
                        let (suffix, point) = if phase == "tap" {
                            let mut parts = suffix.split_whitespace();
                            let id = parts.next().context("missing panel")?;
                            let x = parts.next().context("missing x")?.parse::<f32>()?;
                            let y = parts.next().context("missing y")?.parse::<f32>()?;
                            ensure!(parts.next().is_none(), "unexpected tap arguments");
                            (id, Some([x, y]))
                        } else {
                            (suffix, None)
                        };
                        let panel = wm
                            .panel_poses()
                            .into_iter()
                            .find(|p| p.id.ends_with(suffix))
                            .context("fixture panel unavailable")?;
                        let target = point.map_or(panel.frame.position, |xy| panel.frame.point(xy, 0.));
                        let direction = hyperspace_scene::spatial::sub(target, eye);
                        let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
                        let direction = direction.map(|v| v / length);
                        wm.ray(eye, direction, "hover", "controller_ray:right")?;
                        if phase != "aim" {
                            for edge in ["press", "release"] {
                                wm.ray_controller_select(
                                    eye,
                                    direction,
                                    edge,
                                    "controller_ray:right",
                                )?;
                            }
                        }
                        println!("ok");
                    }
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(4)),
        }
    }
    Ok(())
}
