// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use hyperspace_scene::spatial::{Frame, add, dot, scale, sub};
use hyperspace_scene::{Geometry, ShellPanelNode, SurfaceSource, Tile};
use xr_spatial_kit::taskbar;

pub(super) const WINDOW_ARC: f32 = std::f32::consts::PI / 6.;
#[derive(Clone)]
enum Source {
    Orbit(bool),
    Node(u64, String),
    Window(String),
    Grab(String),
    Orb(String),
    Close(String),
    Minimize(String),
    Curve(String),
    Resize(String, bool),
    Shadow(Box<Source>),
}
struct RayPick {
    direct: bool,
    node: Option<(u64, String)>,
    target: Option<Target>,
    xy: [f32; 2],
    distance: f32,
    normal: [f32; 3],
    companion: Option<String>,
}
struct Draw {
    id: String,
    frame: Frame,
    source: Source,
    radius: f32,
    rim: f32,
    border: f32,
    material: f32,
}
struct ShellPanel<'a> {
    id: String,
    frame: Frame,
    nodes: Vec<ShellPanelNode<'a>>,
}

#[path = "shell_raster.rs"]
mod shell_raster;
pub(super) use shell_raster::ShellRaster;

impl ShellPanel<'_> {
    fn selection_id(&self, selected: &ShellPanelNode<'_>) -> String {
        format!("aether-selection:{}:{}", self.id, selected.node.node_id)
    }
}

fn raster_size(draw: &Draw, density: hyperspace_scene::backend::DesktopDensity) -> (u32, u32) {
    if matches!(draw.source, Source::Shadow(_)) {
        return (1, 1);
    }
    let w = draw.frame.logical[0].round().max(1.) as u32;
    let h = draw.frame.logical[1].round().max(1.) as u32;
    if matches!(draw.source, Source::Window(_)) {
        return (w, h);
    }
    density.raster([w, h]).into()
}
impl Desktop {
    pub(super) fn node_policy<'a>(p: &'a Peer, node: &'a Node) -> &'a str {
        let mut parent = node.parent_id.as_str();
        for _ in 0..512 {
            if parent == "root" {
                break;
            }
            let Some(n) = p.nodes.get(parent) else {
                break;
            };
            if n.spatial_panel {
                return &n.spatial_policy;
            }
            parent = &n.parent_id;
        }
        &p.root.policy
    }
    pub(super) fn panel_command(node: &Node) -> Option<&str> {
        if !node.visible
            || !node.enabled
            || node.parent_id != "root"
            || !node.spatial_panel
            || node.spatial_policy != "head_horizon_spawn"
        {
            return None;
        }
        node.action_id
            .strip_prefix(xr_protocols::PANEL_WINDOW_CONTROLS)
            .filter(|panel| !panel.is_empty())
    }
    pub(super) fn panel_key(key: &str) -> Option<(u64, &str)> {
        let (owner, panel) = key.strip_prefix("component:")?.split_once(':')?;
        Some((owner.parse().ok()?, panel))
    }
    fn managed_panel(&self, key: &str) -> Option<(&Peer, &Node)> {
        let (id, panel) = Self::panel_key(key)?;
        let peer = self.peers.get(&id)?;
        let node = peer.nodes.get(panel)?;
        Self::panel_command(node)?;
        peer.spawn_frames.get(panel)?;
        Some((peer, node))
    }
    pub(super) fn manipulation_frame(&self, key: &str) -> Option<Frame> {
        if let Some((p, n)) = self.managed_panel(key) {
            Some(self.panel_frame(p, n))
        } else {
            self.window_frame(key, 0)
        }
    }
    pub(super) fn set_manipulation_geometry(
        &mut self,
        key: &str,
        position: [f32; 3],
        size: [f32; 2],
        rotation: [f32; 3],
    ) {
        let safe = self.safe_window_position(key, position, size, rotation);
        let rotation = if safe != position {
            hyperspace_scene::spatial::user_facing(safe, self.horizon_head.unwrap().0)
        } else { rotation };
        let position = safe;
        self.moves.remove(key);
        if let Some(w) = self.windows.get_mut(key) {
            w.position = position;
            w.size = size;
            w.rotation = rotation;
        } else if let Some((owner, panel)) = Self::panel_key(key) {
            if let Some(old) = self
                .peers
                .get_mut(&owner)
                .and_then(|p| p.spawn_frames.get_mut(panel))
            {
                let mut frame = Frame::new(position, size, old.logical, rotation);
                if old.curve > 0. {
                    frame.curve = size[0] / WINDOW_ARC;
                }
                *old = frame;
            }
        }
        self.dirty = true;
    }
    pub(super) fn toggle_curve(&mut self, key: &str) {
        if let Some(w) = self.windows.get_mut(key) {
            w.curved = !w.curved;
        } else if let Some((owner, panel)) = Self::panel_key(key) {
            if let Some(frame) = self
                .peers
                .get_mut(&owner)
                .and_then(|p| p.spawn_frames.get_mut(panel))
            {
                frame.curve = if frame.curve > 0. {
                    0.
                } else {
                    frame.size[0] / WINDOW_ARC
                };
            }
        }
        self.changed();
    }
    pub(super) fn close_panel(&self, key: &str) -> Result<bool> {
        let Some((p, n)) = self.managed_panel(key) else {
            return Ok(false);
        };
        // A managed root opts its owner into the close event, including spatial applets.
        Peer::deliver_ui(p.send(
            &self.session,
            "ComponentCommand",
            "",
            json!({"endpoint":p.endpoint,"panel":Self::panel_command(n),"intent":"hide"}),
        ))?;
        Ok(true)
    }
    fn companion_keys(&self) -> impl Iterator<Item = String> + '_ {
        self.windows
            .iter()
            .filter(|(_, w)| self.visible_window(w) && w.has_window_controls())
            .map(|(k, _)| k.clone())
            .chain(self.peers.values().flat_map(|p| {
                p.spawn_frames.keys().filter_map(|id| {
                    Self::panel_command(p.nodes.get(id)?)?;
                    Some(format!("component:{}:{id}", p.id))
                })
            }))
    }
    fn panel_frame(&self, p: &Peer, n: &Node) -> Frame {
        let frame = Frame::new(n.position_m, n.size_m, n.logical_size, n.rotation_degrees);
        if ["head_horizon_spawn", cognitive_widgets::POLICY].contains(&n.spatial_policy.as_str()) {
            p.spawn_frames.get(&n.node_id).copied().unwrap_or(frame)
        } else if n.spatial_policy == "dock_lazy_follow" {
            self.taskbar_follow.frame(frame)
        } else {
            frame
        }
    }
    fn node_base(&self, p: &Peer, node: &Node) -> (Frame, String) {
        let mut parent = node.parent_id.as_str();
        for _ in 0..512 {
            if parent == "root" {
                break;
            }
            let Some(n) = p.nodes.get(parent) else {
                break;
            };
            if n.spatial_panel {
                return (
                    self.panel_frame(p, n),
                    format!("component:{}:{}", p.id, n.node_id),
                );
            }
            parent = &n.parent_id;
        }
        (self.root_frame(p), format!("component:{}:root", p.id))
    }
    fn window_group(&self, key: &str) -> (String, [f32; 3], f32) {
        let mut root = key.to_owned();
        let mut depth = 0;
        for _ in 0..16 {
            let w = &self.windows[&root];
            let Some(parent) = w.state["parent_surface_id"].as_str() else {
                break;
            };
            let key = format!(
                "{}:{parent}",
                w.state["window_server_generation"].as_str().unwrap_or("")
            );
            if !self.windows.contains_key(&key) {
                break;
            }
            root = key;
            depth += 1;
        }
        (
            format!("window:{root}"),
            self.window_frame(&root, 0)
                .map(|f| f.position)
                .unwrap_or([0.; 3]),
            depth as f32 * 0.004,
        )
    }
    pub(super) fn root_frame(&self, p: &Peer) -> Frame {
        let frame = Frame::new(
            p.root.position,
            p.root.size,
            p.root.logical,
            p.root.rotation,
        );
        if p.root.policy == "dock_lazy_follow" {
            self.taskbar_follow.frame(frame)
        } else {
            frame
        }
    }
    pub fn use_direct_shell_panels(&mut self) {
        self.direct_shell_panels = true;
        self.cache_applet_panels = std::env::var_os("VULTRA_DIRECT_SCENE_BASELINE").as_deref()
            != Some(std::ffi::OsStr::new("1"));
    }

    fn batches_shell_node(&self, peer: &Peer, node: &Node) -> bool {
        self.direct_shell_panels
            && ((peer.role == Some(Role::ShellChrome)
                && (peer.id == IMMERSIVE_MENU || matches!(peer.endpoint.as_str(), "dock" | "system_ui")))
                || (peer.id == super::trusted_gate::PANEL_OWNER
                    && peer.role == Some(Role::ProtectedPanelShell))
                || (self.cache_applet_panels && match peer.role {
                    Some(Role::SpatialApplet) => matches!(peer.endpoint.as_str(), "xr-settings" | "xr-zhiwei")
                        && Self::node_policy(peer, node) == "head_horizon_spawn",
                    Some(Role::CognitiveAgent) => Self::node_policy(peer, node) == cognitive_widgets::POLICY
                        && node.style_id != "agent.ghost",
                    _ => false,
                }))
            && matches!(
                node.kind.as_str(),
                "Card" | "Button" | "Text" | "Icon" | "Slider"
            )
    }

    fn node_layout(&self, p: &Peer, node: &Node) -> Option<(Frame, [f32; 4], f32, bool)> {
        // All three islands share the keyboard band. Retire paint and hit
        // geometry together until text input releases the band.
        if !node.visible || node.kind == "Group"
            || (self.navigation.keyboard_visible() && Self::node_policy(p, node) == taskbar::POLICY)
        {
            return None;
        }
        let mut rect = node.rect;
        if node.kind == "Icon"
            && matches!(node.style_id.as_str(), "tile.surface" | "app.art")
            && self
                .hovers
                .values()
                .any(|(owner, target)| *owner == p.id && target == &node.parent_id)
        {
            for axis in 0..2 {
                let extra = rect[axis + 2] * (xr_spatial_kit::controls::HOVER_SCALE - 1.);
                rect[axis] -= extra * 0.5;
                rect[axis + 2] += extra;
            }
        }
        if rect[2] <= 0. || rect[3] <= 0. {
            return None;
        }
        let interactive = ["Button", "Slider", "SurfaceReference"].contains(&node.kind.as_str());
        let mut depth = if interactive {
            0.008
        } else if ["Text", "Icon"].contains(&node.kind.as_str()) {
            0.001
        } else {
            0.
        };
        depth += self
            .lifts
            .get(&(p.id, node.node_id.clone()))
            .copied()
            .unwrap_or(0.);
        let mut parent = node.parent_id.as_str();
        let mut frame = self.root_frame(p);
        let mut managed = false;
        for _ in 0..512 {
            if parent == "root" {
                break;
            }
            let n = p.nodes.get(parent)?;
            if !n.visible {
                return None;
            }
            if n.spatial_panel {
                if ["head_horizon_spawn", cognitive_widgets::POLICY].contains(&n.spatial_policy.as_str())
                    && !p.spawn_frames.contains_key(&n.node_id)
                {
                    return None;
                }
                frame = self.panel_frame(p, n);
                managed = Self::panel_command(n).is_some();
                break;
            }
            rect[0] += n.rect[0];
            rect[1] += n.rect[1];
            if ["Button", "Slider"].contains(&n.kind.as_str()) {
                depth += 0.008
                    + self
                        .lifts
                        .get(&(p.id, n.node_id.clone()))
                        .copied()
                        .unwrap_or(0.);
            }
            parent = &n.parent_id;
        }
        Some((frame, rect, depth, managed))
    }

    pub(super) fn node_frame(&self, p: &Peer, node: &Node) -> Option<Frame> {
        let (frame, rect, depth, managed) = self.node_layout(p, node)?;
        if self.batches_shell_node(p, node) {
            return Some(frame.curved_rect(rect, 0.));
        }
        if managed {
            return Some(frame.curved_rect(rect, depth));
        }
        let mut child = frame.rect(rect, depth);
        // Keep taskbar glyphs, trays and hit geometry on the same curved ribbon.
        if Self::node_policy(p, node) == taskbar::POLICY {
            child.curve = frame.curve;
        }
        Some(child)
    }
    /// Only acknowledged, visible, flat top-level focus can become a native layer.
    pub fn focus_quad_window(&self) -> Option<&str> {
        if self.focus_applied {
            self.selected_flat_window()
        } else {
            None
        }
    }

    pub fn agent_companion(
        &self,
        eyes: [xr_agent_avatar::Eye; 2],
    ) -> (Option<xr_agent_avatar::Presentation>, Option<&str>) {
        self.companion_scene().map_or((None, None), |scene| {
            (
                xr_agent_avatar::present(scene, eyes),
                scene.deictic_target(),
            )
        })
    }

    pub fn companion_scene(&self) -> Option<hyperspace_scene::backend::CompanionScene<'_>> {
        if self.opaque_session.is_some() { return None; }
        let dock = self.peers.values().find(|peer| {
            peer.endpoint == "dock"
                && peer.role == Some(Role::ShellChrome)
                && peer.root.policy == taskbar::POLICY
        })?;
        let translate = |mut frame: Frame| {
            frame.position = add(frame.position, self.ui_offset);
            frame
        };
        let visible_frame = |key: &str| {
            self.windows
                .get(key)
                .filter(|window| self.visible_window(window))?;
            self.window_frame(key, 0).map(translate)
        };
        let focus = self.focus.as_deref().and_then(visible_frame);
        let fullscreen_media = self
            .focus
            .as_ref()
            .and_then(|key| self.windows.get(key))
            .is_some_and(|window| window.state["fullscreen"] == true);
        let (progress, target) =
            self.agent_presence
                .as_ref()
                .map_or((None, None), |(_, state, target)| {
                    let target = target
                        .as_deref()
                        .and_then(|id| visible_frame(id).map(|frame| (frame, id)));
                    (state.progress(), target)
                });
        let progress = progress.or_else(|| self.peers.values().flat_map(|p| p.widget_surfaces.values())
            .find_map(|surface| surface.aura_progress()));
        Some(hyperspace_scene::backend::CompanionScene {
            model: self.agent_skin.model(),
            dock: translate(self.root_frame(dock)),
            focus,
            target,
            progress,
            fullscreen: fullscreen_media && self.fullscreen_convergence,
        })
    }

    fn selected_flat_window(&self) -> Option<&str> {
        let key = self.focus.as_ref()?;
        let w = self.windows.get(key)?;
        (self.visible_window(w) && w.has_window_controls() && !w.curved).then_some(key.as_str())
    }

    pub(super) fn window_frame(&self, k: &str, level: u32) -> Option<Frame> {
        let w = self.windows.get(k)?;
        if let Some(orbit) = &self.orbit
            && w.state["parent_surface_id"].is_null()
            && orbit.active.as_deref() != Some(k)
        {
            return None;
        }
        let logical = Self::logical(w);
        if !w.placed {
            return None;
        }
        let mut frame = Frame::new(w.position, w.size, logical, w.rotation);
        // Reserve the gate only while its protected peer is visible. Both hit
        // testing and drawing use this frame, including the window controls.
        if w.has_window_controls()
            && let Some((eye, _)) = self.horizon_head
            && let Some(gate) = self.peers.get(&super::trusted_gate::PANEL_OWNER)
                .and_then(|p| p.spawn_frames.get(super::trusted_gate::PANEL))
        {
            let g = sub(gate.position, eye);
            let v = sub(frame.position, eye);
            let gd = g[0].hypot(g[2]);
            let vd = v[0].hypot(v[2]);
            let yaw = (g[0] * v[2] - v[0] * g[2]).atan2(g[0] * v[0] + g[2] * v[2]).abs();
            if yaw <= (gate.size[0] * 0.5).atan2(gd) + (w.size[0] * 0.5).atan2(vd) + 3_f32.to_radians() {
                let top = g[1].atan2(gd) + (gate.size[1] * 0.5).atan2(gd) + 3_f32.to_radians();
                let centre = Self::above_elevation(eye, frame.position, w.size, logical, top);
                if centre != frame.position {
                    frame = Frame::new(centre, w.size, logical, hyperspace_scene::spatial::user_facing(centre, eye));
                }
            }
        }
        frame.curve = if w.curved { w.size[0] / WINDOW_ARC } else { 0. };
        if let Some(pk) = w.parent_key() {
            if level >= 16 || self.windows.get(&pk)?.owner != w.owner {
                return None;
            }
            let parent = self.window_frame(&pk, level + 1)?;
            let [pw, ph] = parent.logical;
            let [width, height] = logical;
            let x = w.state["popup_x"].as_f64().unwrap_or(0.) as f32;
            let y = w.state["popup_y"].as_f64().unwrap_or(0.) as f32;
            // XDG toplevels do not have a parent-relative position. Preserve
            // real popup, IME and subsurface coordinates, including negatives.
            let rect = if w.is_dialog() {
                let scale = 1_f32.min(pw / width).min(ph / height);
                let (dw, dh) = (width * scale, height * scale);
                let (dx, dy) = if w.state["role"] == "toplevel" {
                    ((pw - dw) * 0.5, (ph - dh) * 0.5)
                } else {
                    (
                        x.clamp(0., (pw - dw).max(0.)),
                        y.clamp(0., (ph - dh).max(0.)),
                    )
                };
                [dx, dy, dw, dh]
            } else {
                [x, y, width, height]
            };
            frame = parent.curved_rect(rect, 0.004);
            frame.logical = logical;
        }
        Some(frame)
    }
    pub(super) fn visible_window(&self, w: &Window) -> bool {
        let mut current = w;
        for _ in 0..=16 {
            if current.owner != w.owner
                || current.minimized
                || !current.placed
                || current.state["mapped"] == false
                || current.frame == 0
            {
                return false;
            }
            let Some(key) = current.parent_key() else {
                return current.state["parent_surface_id"].is_null()
                    && current.state["workspace"].as_u64().unwrap_or(0)
                        == u64::from(self.workspace);
            };
            let Some(parent) = self.windows.get(&key) else {
                return false;
            };
            current = parent;
        }
        false
    }
    pub(super) fn companion_frame(&self, k: &str, kind: &str) -> Option<Frame> {
        let panel = self.managed_panel(k).is_some();
        if !panel
            && !self
                .windows
                .get(k)
                .is_some_and(|w| self.visible_window(w) && w.has_window_controls())
        {
            return None;
        }
        let frame = self.manipulation_frame(k)?;
        let unit = frame.size[0] / frame.logical[0];
        let height = 24.;
        let bar_width = (frame.logical[0] * 0.24).clamp(144., 220.);
        // Centre the complete companion group instead of the grab capsule alone.
        let controls_width = if panel { 126. } else { 168. };
        let bar_x = (frame.logical[0] - bar_width + controls_width) / 2.;
        let y = frame.logical[1] + 32.;
        let rect = match kind {
            "grab" => [bar_x, y - height / 2., bar_width, height],
            "orb" => [bar_x - 42., y - 16., 32., 32.],
            "curve" => [bar_x - 84., y - 16., 32., 32.],
            "minimize" if !panel => [bar_x - 126., y - 16., 32., 32.],
            "close" => [bar_x - controls_width, y - 16., 32., 32.],
            "resize-left" => [-30., frame.logical[1] - 12., 24., 24.],
            "resize-right" => [frame.logical[0] + 6., frame.logical[1] - 12., 24., 24.],
            _ => return None,
        };
        if kind.starts_with("resize-") {
            return Some(frame.rect(rect, 0.006));
        }
        let mut plane = frame;
        plane.curve = 0.;
        let lift = self
            .companion_lifts
            .get(&format!("{kind}:{k}"))
            .copied()
            .unwrap_or(0.);
        let mut out = plane.rect(rect, 0.008 + lift);
        out.size[1] = rect[3] * unit;
        Some(out)
    }
    fn draws(&self) -> Vec<Draw> {
        let mut out = Vec::new();
        for p in self.peers.values() {
            if self.opaque_session.is_some() && !(p.id == super::trusted_gate::PANEL_OWNER && self.physical_approval_pending()) && !(self.immersive_overlay &&
                (p.id == IMMERSIVE_MENU && !self.immersive_controls || self.immersive_controls && p.endpoint == "system_ui")) {
                continue;
            }
            for node in self.ordered_nodes(p) {
                if self.opaque_session.is_some() && p.endpoint == "system_ui" &&
                    Self::node_policy(p,node) != "head_horizon_spawn" { continue; }
                let Some(frame) = self.node_frame(p, node) else {
                    continue;
                };
                if node.kind == "SurfaceReference"
                    && !self.windows.contains_key(&format!(
                        "{}:{}",
                        node.window_server_generation, node.surface_id
                    ))
                {
                    continue;
                }
                let button = node.kind == "Button";
                let icon_button = button
                    && ["dock.app-icon", "dock.active-icon", "dock.status-icon"]
                        .contains(&node.style_id.as_str());
                let glass = node.kind == "Card"
                    && [
                        "dock.background",
                        "panel.background",
                        "panel.glass",
                        "dock.island",
                    ]
                    .contains(&node.style_id.as_str());
                let radius = if node.kind == "Text" || node.kind == "Icon" {
                    0.
                } else if node.style_id == "slider.capsule" || node.style_id == "dock.island" {
                    node.rect[3] / 2.
                } else if node.style_id == "panel.glass" {
                    self.shell_theme.radius("panel")
                } else if matches!(node.style_id.as_str(), "tile.surface" | "tile.active") {
                    self.shell_theme.radius("tile")
                } else if matches!(node.style_id.as_str(), "cover.surface" | "cover.selected") {
                    self.shell_theme.radius("cover")
                } else if node.kind == "Slider" {
                    11.
                } else if node.style_id == "dock.background" {
                    node.rect[3] / 2.
                } else if icon_button {
                    12.
                } else if node.style_id.starts_with("dock.") {
                    node.rect[3] / 2.
                } else if node.kind == "SurfaceReference" {
                    16.
                } else if glass {
                    20.
                } else {
                    12.
                };
                out.push(Draw {
                    id: format!("node:{}:{}", p.id, node.node_id),
                    frame: if node.style_id == "taskbar.running" {
                        frame.rect(
                            [-5., -4., frame.logical[0] + 10., frame.logical[1] + 8.],
                            0.,
                        )
                    } else {
                        frame
                    },
                    source: Source::Node(p.id, node.node_id.clone()),
                    radius,
                    rim: if icon_button {
                        0.75
                    } else if node.kind == "SurfaceReference" {
                        2.
                    } else if node.style_id == "agent.ghost" {
                        1.5
                    } else if button || glass {
                        1.
                    } else {
                        0.
                    },
                    border: if icon_button {
                        0.16
                    } else if matches!(node.style_id.as_str(), "button.secondary" | "dock.pill") {
                        0.42
                    } else if matches!(node.style_id.as_str(), "keyboard.key" | "keyboard.active") {
                        0.25
                    } else if node.kind == "SurfaceReference" {
                        0.5
                    } else if node.style_id == "agent.ghost" {
                        0.32
                    } else if button {
                        0.18
                    } else if glass {
                        0.22
                    } else {
                        0.
                    },
                    material: if node.style_id == "taskbar.running" {
                        6.
                    } else if glass {
                        1.
                    } else if node.kind == "SurfaceReference" {
                        2.
                    } else if node.kind == "Slider" {
                        5.
                    } else if button || node.kind == "Card" || node.kind == "Slider" {
                        3.
                    } else {
                        0.
                    },
                });
            }
        }
        if self.opaque_session.is_some() { return out; }
        for (k, w) in self.windows.iter().filter(|(_, w)| self.visible_window(w)) {
            let Some(frame) = self.window_frame(k, 0) else {
                continue;
            };
            out.push(Draw {
                id: format!("window:{k}"),
                frame,
                source: Source::Window(k.clone()),
                radius: 16.,
                rim: if w.windowless_files() { 0. } else { 1.5 },
                border: if w.windowless_files() { 0. } else { 0.5 },
                material: if w.windowless_files() { 0. } else { 2. },
            });
        }
        // Both measurement arms present the same undecorated client content.
        // A popup, a second window or component geometry keeps the full scene.
        if self.single_window_trial
            && self.orbit_neighbour(true).is_none()
            && let [draw] = out.as_mut_slice()
            && matches!(&draw.source, Source::Window(key) if self.selected_flat_window() == Some(key.as_str()))
        {
            draw.radius = 0.;
            draw.rim = 0.;
            draw.border = 0.;
            draw.material = 0.;
            return out;
        }
        if let Some(hints) = self.orbit.as_ref().and_then(|orbit| orbit.hints) {
            for (index, frame) in hints.into_iter().enumerate() {
                let forward = index == 1;
                if self.orbit_neighbour(forward).is_some() {
                    out.push(Draw {
                        id: if forward {
                            "orbit:next"
                        } else {
                            "orbit:previous"
                        }
                        .into(),
                        source: Source::Orbit(forward),
                        frame,
                        radius: 8.,
                        rim: 1.,
                        border: 0.22,
                        material: 1.,
                    });
                }
            }
        }
        for k in self.companion_keys() {
            let expanded =
                self.focus.as_deref() == Some(&k) || self.expanded_orbs.values().any(|key| key == &k);
            for (kind, source) in [
                ("grab", Source::Grab(k.clone())),
                ("orb", Source::Orb(k.clone())),
                ("resize-left", Source::Resize(k.clone(), true)),
                ("resize-right", Source::Resize(k.clone(), false)),
                ("close", Source::Close(k.clone())),
                ("minimize", Source::Minimize(k.clone())),
                ("curve", Source::Curve(k.clone())),
            ] {
                if !expanded && ["close", "minimize", "curve"].contains(&kind) {
                    continue;
                }
                if let Some(frame) = self.companion_frame(&k, kind) {
                    let resize = matches!(source, Source::Resize(_, _));
                    out.push(Draw {
                        id: format!("{kind}:{k}"),
                        frame,
                        source,
                        radius: match kind {
                            "grab" => frame.logical[1] / 2.,
                            _ if resize => 0.,
                            _ => 16.,
                        },
                        rim: if resize { 0. } else { 0.75 },
                        border: if resize { 0. } else { 0.22 },
                        material: if resize { 0. } else { 1. },
                    });
                }
            }
        }
        let mut decorated = Vec::with_capacity(out.len() * 2);
        for d in out {
            let tray = matches!(&d.source, Source::Node(id,key) if
                ["dock.app-icon","dock.active-icon","dock.status-icon","dock.battery-pill"]
                    .contains(&self.peers[id].nodes[key].style_id.as_str()));
            if [1., 2., 3., 5.].contains(&d.material) && !tray {
                let w = d.frame.logical[0];
                let h = d.frame.logical[1];
                let spread = 12.;
                let elevation = match &d.source {
                    Source::Node(id, key) if [3., 5.].contains(&d.material) => {
                        0.008 + self.lifts.get(&(*id, key.clone())).copied().unwrap_or(0.)
                    }
                    _ => 0.,
                };
                decorated.push(Draw {
                    id: format!("shadow:{}", d.id),
                    frame: Frame {
                        position: add(
                            sub(d.frame.position, scale(d.frame.normal(), elevation + 0.003)),
                            scale(d.frame.down, elevation * 0.6 + 0.003),
                        ),
                        size: [
                            d.frame.size[0] * (w + spread * 2.) / w,
                            d.frame.size[1] * (h + spread * 2.) / h,
                        ],
                        logical: [w + spread * 2., h + spread * 2.],
                        ..d.frame
                    },
                    source: Source::Shadow(Box::new(d.source.clone())),
                    radius: d.radius,
                    rim: spread,
                    border: 0.,
                    material: 4.,
                });
            }
            decorated.push(d);
        }
        decorated
    }
    fn raster_key(&self, draw: &Draw) -> Value {
        let state = match &draw.source {
            Source::Node(id, node) => {
                let n = &self.peers[id].nodes[node];
                let window = self
                    .windows
                    .get(&format!("{}:{}", n.window_server_generation, n.surface_id));
                // Geometry, interaction state and slider value live in the SSBO.
                // Cache keys contain only glyph/icon content and source pixels.
                json!([
                    n.kind,
                    n.text,
                    n.icon_id,
                    n.style_id,
                    n.enabled,
                    window.map(|w| (w.frame, w.width, w.height))
                ])
            }
            Source::Window(k) => {
                let w = &self.windows[k];
                json!([w.frame, w.width, w.height])
            }
            Source::Grab(_) | Source::Orbit(_) => Value::Null,
            Source::Orb(_) => json!("more"),
            Source::Close(_) => json!("close"),
            Source::Minimize(_) => json!("minimize"),
            Source::Curve(_) => json!("curve"),
            Source::Resize(_, left) => json!(left),
            Source::Shadow(_) => Value::Null,
        };
        json!([draw.frame.logical, state])
    }
    fn surface_source(&self, source: &Source) -> SurfaceSource {
        let referenced;
        let key = match source {
            Source::Grab(_) | Source::Orbit(_) => return SurfaceSource::AnalyticGlass,
            Source::Shadow(_) => return SurfaceSource::ShadowMask,
            Source::Window(key) => key.as_str(),
            Source::Node(peer, id) => {
                let node = &self.peers[peer].nodes[id];
                if node.kind != "SurfaceReference" {
                    return SurfaceSource::PanelRaster;
                }
                referenced = format!("{}:{}", node.window_server_generation, node.surface_id);
                referenced.as_str()
            }
            Source::Orb(_)
            | Source::Close(_)
            | Source::Minimize(_)
            | Source::Curve(_)
            | Source::Resize(_, _) => return SurfaceSource::PanelRaster,
        };
        if self.external_windows.contains_key(key) {
            SurfaceSource::ImportedBuffer(format!("window:{key}"))
        } else {
            SurfaceSource::PanelRaster
        }
    }
    fn batched_draw(&self, draw: &Draw) -> bool {
        let source = match &draw.source {
            Source::Shadow(base) => base.as_ref(),
            source => source,
        };
        matches!(source, Source::Node(peer, id)
            if self.batches_shell_node(&self.peers[peer], &self.peers[peer].nodes[id]))
    }

    fn shell_panels(&self, draws: &[Draw]) -> Vec<ShellPanel<'_>> {
        if !self.direct_shell_panels {
            return Vec::new();
        }
        let mut groups = BTreeMap::new();
        for draw in draws {
            let Source::Node(owner, id) = &draw.source else {
                continue;
            };
            let peer = &self.peers[owner];
            let node = &peer.nodes[id];
            if !self.batches_shell_node(peer, node) {
                continue;
            }
            let (base, mut rect, depth, _) = self.node_layout(peer, node).expect("visible node draw");
            if node.style_id == "taskbar.running" {
                rect = [rect[0] - 5., rect[1] - 4., rect[2] + 10., rect[3] + 8.];
            }
            let (_, group) = self.node_base(peer, node);
            let hovered = self.hovers.values().any(|(p, n)| p == owner && n == id);
            let pressed = self.captures.values().any(
                |capture| matches!(&capture.target, Target::Node(p, n) if p == owner && n == id),
            );
            groups
                .entry(group)
                .or_insert_with(|| (base, Vec::new()))
                .1
                .push(ShellPanelNode {
                    depth,
                    node,
                    rect,
                    radius: draw.radius,
                    rim: draw.rim,
                    hovered,
                    pressed,
                });
        }
        groups
            .into_iter()
            .map(|(group, (base, mut nodes))| {
                // Preserve the source planes when flattening a panel. Equal-depth
                // siblings keep their scene traversal order.
                nodes.sort_by(|a, b| a.depth.total_cmp(&b.depth));
                let [mut left, mut top, mut right, mut bottom] =
                    [0., 0., base.logical[0], base.logical[1]];
                for n in &nodes {
                    let [x, y, width, height] = n.rect;
                    left = left.min(x.floor());
                    top = top.min(y.floor());
                    right = right.max((x + width).ceil());
                    bottom = bottom.max((y + height).ceil());
                }
                let frame = base.curved_rect(
                    [left, top, (right - left).ceil(), (bottom - top).ceil()],
                    0.,
                );
                for n in &mut nodes {
                    n.rect[0] -= left;
                    n.rect[1] -= top;
                }
                ShellPanel {
                    id: format!("shell-panel:{group}"),
                    frame,
                    nodes,
                }
            })
            .collect()
    }

    pub fn panels(
        &mut self,
        rasterize: impl Fn(Tile<'_>, [u32; 2], [u32; 2], &Theme) -> Result<Vec<u8>>,
        profile: bool,
    ) -> Result<Option<(&[Panel], bool)>> {
        if !self.dirty {
            if !std::mem::take(&mut self.panel_pixels_changed) {
                return Ok(None);
            }
            for (key, damage) in std::mem::take(&mut self.pending_damage) {
                let index = self.native_window_panels[&key];
                self.prepared_panels[index].damage = Some(damage);
            }
            return Ok(Some((&self.prepared_panels, false)));
        }
        self.dirty = false;
        self.panel_pixels_changed = false;
        self.native_window_panels.clear();
        let started = std::time::Instant::now();
        let palette = Arc::clone(&self.shell_theme);
        let theme = palette.as_ref();
        let mut panels = std::mem::take(&mut self.prepared_panels);
        panels.clear();
        let draws = self.draws();
        let mut live: BTreeSet<_> = draws.iter().map(|d| d.id.clone()).collect();
        let mut updates = Vec::new();
        let mut old_shells = std::mem::take(&mut self.shell_cache);
        let mut shells = BTreeMap::new();
        for shell in self.shell_panels(&draws) {
            if let Some(selected) = self.selected_cover(&shell) {
                let logical = [selected.rect[2], selected.rect[3]].map(|v| v.round() as u32);
                let [width, height] = self.density.raster(logical);
                let cache_id =
                    format!("aether-cover-outline:{width}x{height}:{}", theme.radius("cover"));
                let pixels = if let Some((_, cached)) =
                    self.raster_cache.get(&cache_id).and_then(|e| e.front())
                {
                    Arc::clone(cached)
                } else {
                    let pixels = Arc::new(PanelPixels::owned(rasterize(
                        Tile::CoverOutline,
                        logical,
                        [width, height],
                        theme,
                    )?));
                    updates.push((cache_id.clone(), Value::Null, Arc::clone(&pixels)));
                    pixels
                };
                live.insert(cache_id);
                panels.push(Panel {
                    id: shell.selection_id(selected),
                    width,
                    height,
                    bgra: pixels,
                    damage: None,
                });
            }
            let logical = shell.frame.logical.map(|n| n as u32);
            let [width, height] = self.density.raster(logical);
            let (cache, pixels, damage) = shell_raster::update_shell(
                old_shells.remove(&shell.id), &shell.nodes, self.palette_revision, logical,
                [width, height], theme, &rasterize,
            )?;
            shells.insert(shell.id.clone(), cache);
            panels.push(Panel { id: shell.id, width, height, bgra: pixels, damage });
        }
        self.shell_cache = shells;
        self.raster_cache.retain(|id, _| live.contains(id));
        for (id, key, pixels) in updates {
            self.raster_cache
                .insert(id, VecDeque::from([(key, pixels)]));
        }
        let mut hits = 0usize;
        let mut misses = 0usize;
        for draw in draws {
            if self.batched_draw(&draw)
                || matches!(
                    self.surface_source(&draw.source),
                    SurfaceSource::ImportedBuffer(_)
                )
            {
                continue;
            }
            if let Source::Window(k) = &draw.source {
                let w = &self.windows[k];
                let (width, height) = raster_size(&draw, self.density);
                if (w.width, w.height) == (width, height) {
                    self.native_window_panels.insert(k.clone(), panels.len());
                    // The spatial shader clips the rounded outline. A native-size
                    // window already owns exactly the pixels the atlas needs.
                    panels.push(Panel {
                        id: draw.id,
                        width,
                        height,
                        bgra: w.pixels.clone(),
                        damage: self.pending_damage.remove(k),
                    });
                    continue;
                }
            }
            let key = match draw.source { Source::Window(_) => self.raster_key(&draw), _ => json!([self.palette_revision, self.raster_key(&draw)]) };
            if let Some(pixels) = self
                .raster_cache
                .get(&draw.id)
                .and_then(|entries| entries.iter().find(|(k, _)| k == &key))
                .map(|(_, pixels)| pixels.clone())
            {
                let (width, height) = raster_size(&draw, self.density);
                panels.push(Panel {
                    id: draw.id,
                    width,
                    height,
                    bgra: pixels,
                    damage: None,
                });
                hits += 1;
                continue;
            }
            misses += 1;
            let width = draw.frame.logical[0].round().max(1.) as u32;
            let height = draw.frame.logical[1].round().max(1.) as u32;
            fn window_tile(window: &Window) -> Tile<'_> {
                Tile::Window {
                    width: window.width,
                    height: window.height,
                    bgra: &window.pixels,
                }
            }
            let tile = match &draw.source {
                Source::Node(id, key) => {
                    let node = &self.peers[id].nodes[key];
                    if node.kind == "SurfaceReference" {
                        let key = format!("{}:{}", node.window_server_generation, node.surface_id);
                        self.windows
                            .get(&key)
                            .map_or(Tile::Transparent, window_tile)
                    } else {
                        Tile::Node(node)
                    }
                }
                Source::Window(key) => window_tile(&self.windows[key]),
                Source::Grab(_) | Source::Shadow(_) | Source::Orbit(_) => Tile::Transparent,
                Source::Resize(_, left) => Tile::Resize { left: *left },
                Source::Orb(_) => Tile::Icon("ukui-xr-more"),
                Source::Close(_) => Tile::Icon("ukui-xr-close"),
                Source::Minimize(_) => Tile::Icon("ukui-xr-minimize"),
                Source::Curve(_) => Tile::Icon("ukui-xr-curve"),
            };
            let (raster_w, raster_h) = raster_size(&draw, self.density);
            let pixels = Arc::new(PanelPixels::owned(rasterize(
                tile,
                [width, height],
                [raster_w, raster_h],
                theme,
            )?));
            let variants = if matches!(&draw.source, Source::Node(id,node) if ["Button","Slider"].contains(&self.peers[id].nodes[node].kind.as_str()))
            {
                3
            } else {
                1
            };
            let entries = self.raster_cache.entry(draw.id.clone()).or_default();
            while entries.len() >= variants {
                entries.pop_front();
            }
            entries.push_back((key, pixels.clone()));
            panels.push(Panel {
                id: draw.id,
                width: raster_w,
                height: raster_h,
                bgra: pixels,
                damage: None,
            });
        }
        let elapsed = started.elapsed();
        if profile || elapsed.as_millis() >= 8 {
            eprintln!(
                "XR_UI_RASTER panels={} hits={hits} misses={misses} elapsed_us={}",
                panels.len(),
                elapsed.as_micros()
            );
        }
        ensure!(panels.len() <= 2048, "draw limit exceeded");
        // Embedded SurfaceReference nodes bake a separate scaled image. Keep the
        // full raster path for their source windows, including offscreen references.
        for node in self.peers.values().flat_map(|peer| peer.nodes.values()) {
            if node.kind == "SurfaceReference" {
                self.native_window_panels.remove(&format!(
                    "{}:{}",
                    node.window_server_generation, node.surface_id
                ));
            }
        }
        self.pending_damage.clear();
        self.prepared_panels = panels;
        Ok(Some((&self.prepared_panels, true)))
    }
    pub fn prepared_panels(&self) -> &[Panel] {
        &self.prepared_panels
    }
    fn selected_cover<'a, 'n>(&self, shell: &'a ShellPanel<'n>) -> Option<&'a ShellPanelNode<'n>> {
        let AetherTheme::Official { id } = self.aether_theme.as_ref()? else {
            return None;
        };
        let preset = id.id().strip_prefix("aether.")?;
        shell.nodes.iter().find(|n| {
            n.node.enabled
                && n.node.kind == "Button"
                && n.node.action_id.strip_prefix("theme:") == Some(preset)
        })
    }
    pub fn panel_poses(&self) -> Vec<Geometry> {
        let palette = Arc::clone(&self.shell_theme);
        let theme = palette.as_ref();
        let draws = self.draws();
        let mut geometry = Vec::new();
        for shell in self.shell_panels(&draws) {
            if let Some(selected) = self.selected_cover(&shell) {
                let frame = shell.frame.curved_rect(selected.rect, 0.002);
                geometry.push(Geometry {
                footer_plane: None,
                    source: SurfaceSource::PanelRaster,
                    id: shell.selection_id(selected),
                    frame, radius: 0., rim: 0., border: 0., material: 0.,
                    anchor: shell.frame.position, group: shell.id.clone(), layer: 0.002,
                    tint: theme.colour("accent"), controls: [0.; 4],
                });
            }
            geometry.push(Geometry {
                footer_plane: None,
                source: SurfaceSource::PanelRaster, id: shell.id.clone(), frame: shell.frame,
                radius: 0., rim: 0., border: 0., material: 0., anchor: shell.frame.position,
                group: shell.id, layer: 0., tint: [1.; 4], controls: [0.; 4],
            });
        }
        let mut footer_planes = BTreeMap::new();
        geometry.extend(draws.into_iter()
            .filter(|draw| !self.batched_draw(draw))
            .map(|d| {
                let original = if let Source::Shadow(base) = &d.source {
                    base.as_ref()
                } else {
                    &d.source
                };
                let (anchor, group, mut layer) = match original {
                    Source::Node(id, node) => {
                        let p = &self.peers[id];
                        let (base, group) = self.node_base(p, &p.nodes[node]);
                        (
                            base.position,
                            group,
                            dot(sub(d.frame.position, base.position), base.normal()),
                        )
                    }
                    Source::Orbit(_) => (d.frame.position, d.id.clone(), 0.),
                    Source::Window(k) => {
                        let (group, anchor, layer) = self.window_group(k);
                        (anchor, group, layer)
                    }
                    Source::Grab(k)
                    | Source::Orb(k)
                    | Source::Close(k)
                    | Source::Minimize(k)
                    | Source::Curve(k)
                    | Source::Resize(k, _) => {
                        let (group, anchor, layer) = if let Some((p, n)) = self.managed_panel(k) {
                            (k.clone(), self.panel_frame(p, n).position, 0.)
                        } else {
                            self.window_group(k)
                        };
                        (anchor, group, layer + 0.008 + self.companion_lifts.get(d.id.strip_prefix("shadow:").unwrap_or(&d.id)).copied().unwrap_or(0.))
                    }
                    Source::Shadow(_) => unreachable!(),
                };
                if matches!(d.source, Source::Shadow(_)) && matches!(original, Source::Window(_)) {
                    layer -= 0.01;
                }
                let (tint, controls) = match original {
                    Source::Node(id,key) => {
                        let n = &self.peers[id].nodes[key];
                        let hovered = self.hovers.values().any(|(owner, node)| owner == id && node == key);
                        let pressed = self.captures.values().any(|c| matches!(&c.target,Target::Node(owner,node) if owner==id && node==key));
                        let tint = theme.colour(&n.style_id);
                        (tint, [if hovered {1.} else {0.}, if pressed {1.} else {0.}, ((n.value-n.min)/(n.max-n.min).max(0.0001)).clamp(0.,1.), 0.])
                    }
                    _ => {
                        let hovered = self.companion_hovers.values().any(|id| id == &d.id);
                        let pressed = self.captures.values().any(|c| match (&c.target,original) {
                            (Target::Move(a),Source::Grab(b)) | (Target::Orb(a),Source::Orb(b)) |
                            (Target::Close(a),Source::Close(b)) | (Target::Minimize(a),Source::Minimize(b)) |
                            (Target::Curve(a),Source::Curve(b)) => a==b,
                            _ => false,
                        });
                        (theme.colour("card"), [if hovered {1.} else {0.},if pressed {1.} else {0.},0.,if matches!(original,Source::Grab(_)){1.}else{0.}])
                    }
                };
                let footer_plane = match &d.source {
                    Source::Grab(k) | Source::Orb(k) | Source::Close(k) | Source::Minimize(k) | Source::Curve(k) => {
                        let lift = self.companion_lifts.get(&d.id).copied().unwrap_or(0.);
                        let next = footer_planes.len();
                        Some(*footer_planes.entry((k.clone(), lift.to_bits())).or_insert(next))
                    }
                    _ => None,
                };
                Geometry {
                    footer_plane,
                    source: self.surface_source(&d.source),
                    tint, controls,
                    id: d.id,
                    frame: d.frame,
                    radius: d.radius,
                    rim: d.rim,
                    border: d.border,
                    material: d.material,
                    anchor,
                    group,
                    layer,
                }
            }));
        geometry
    }
    pub fn animate(&mut self, dt: f32) -> bool {
        let mut changed = std::mem::take(&mut self.placement_changed);
        if let Some((eye, _)) = self.horizon_head
            && !self.moves.is_empty()
        {
            let step = Duration::from_secs_f32(dt);
            let moving: Vec<_> = self.moves.keys().cloned().collect();
            self.moves.retain(|key, motion| {
                let window = self
                    .windows
                    .get_mut(key)
                    .expect("removed windows retire their motion");
                let (position, done) = motion.advance(step);
                window.position = position;
                window.rotation = hyperspace_scene::spatial::user_facing(position, eye);
                if done {
                    self.state_dirty = true;
                }
                !done
            });
            for key in moving { self.clear_window_overlap(&key); }
            changed = true;
        }
        let smoothing = 1. - (-dt / 0.075).exp();
        for p in self.peers.values() {
            for n in p
                .nodes
                .values()
                .filter(|n| ["Button", "Slider", "SurfaceReference"].contains(&n.kind.as_str()))
            {
                let id = (p.id, n.node_id.clone());
                let hovered = self.hovers.values().any(|v| v == &id);
                let pressed = self.captures.values().any(|c| matches!(&c.target, Target::Node(owner,key) if (*owner,key)==(p.id,&n.node_id)));
                let value = self.lifts.entry(id).or_insert(0.);
                let target = if pressed {
                    -0.006
                } else if hovered {
                    0.010
                } else {
                    0.
                };
                let step = (target - *value) * smoothing;
                if step.abs() > 0.000001 {
                    *value += step;
                    changed = true;
                } else {
                    changed |= *value != target;
                    *value = target;
                }
            }
        }
        let controls: Vec<(String, bool, bool)> = if self.spatial_fast_path {
            // Companion animation needs only visible window controls. Building
            // all UI draw geometry (and its theme/hover state) here repeated
            // the whole scene traversal before the actual render preparation.
            let mut controls = Vec::new();
            for key in self.companion_keys() {
                for kind in ["grab", "orb", "close", "minimize", "curve"] {
                    if !["grab", "orb"].contains(&kind)
                        && self.focus.as_ref() != Some(&key)
                        && !self.expanded_orbs.values().any(|panel| panel == &key)
                    {
                        continue;
                    }
                    let id = format!("{kind}:{key}");
                    let hovered = self.companion_hovers.values().any(|v| v == &id);
                    let pressed = self.captures.values().any(|c| match (&c.target, kind) {
                        (Target::Move(k), "grab")
                        | (Target::Orb(k), "orb")
                        | (Target::Close(k), "close")
                        | (Target::Minimize(k), "minimize")
                        | (Target::Curve(k), "curve") => k == &key,
                        _ => false,
                    });
                    controls.push((id, hovered, pressed));
                }
            }
            controls
        } else {
            self.panel_poses()
                .into_iter()
                .filter(|g| {
                    ["grab:", "orb:", "close:", "minimize:", "curve:"]
                        .iter()
                        .any(|p| g.id.starts_with(p))
                })
                .map(|g| (g.id, g.controls[0] > 0., g.controls[1] > 0.))
                .collect()
        };
        self.companion_lifts
            .retain(|id, _| controls.iter().any(|g| &g.0 == id));
        for (id, hovered, pressed) in controls {
            let target = if pressed {
                -0.006
            } else if hovered {
                0.010
            } else {
                0.
            };
            let value = self.companion_lifts.entry(id).or_insert(0.);
            let next = *value + (target - *value) * smoothing;
            let next = if (target - next).abs() < 0.000001 {
                target
            } else {
                next
            };
            changed |= next != *value;
            *value = next;
        }
        changed
    }
    pub fn layout(&self, offset: usize, limit: usize) -> Value {
        let draws = self.draws();
        let items: Vec<_> = draws.iter().skip(offset).take(limit.min(32)).map(|d| {
            let mut item = json!({"id":d.id,"position_m":d.frame.position,"right":d.frame.right,"down":d.frame.down,"normal":d.frame.normal(),"size_m":d.frame.size,"logical_size":d.frame.logical,"curve_radius_m":d.frame.curve,"corner_radius_px":d.radius,"rim_width_px":d.rim,"rim_alpha":d.border,"material":d.material,"rim_alpha_top_left":if d.material==1. {0.28}else{d.border},"rim_alpha_bottom_right":if d.material==1. {0.08}else{d.border},"extrusion_depth_m":match d.material as u32 {1=>0.006,2=>0.003,3=>0.002,_=>0.},"shadow_spread_px":if d.material==4. {d.rim}else{0.}});
            if let Source::Node(owner, id) = &d.source {
                let peer = &self.peers[owner];
                let node = &peer.nodes[id];
                if peer.endpoint == "system_ui" && matches!(node.style_id.as_str(), "keyboard.key" | "keyboard.active")
                    && (node.node_id.starts_with("key-") || node.node_id.starts_with("keyboard-")) {
                    item["keyboard_legend"] = json!(&node.text);
                    item["keyboard_active"] = json!(node.style_id == "keyboard.active");
                }
            }
            item
        }).collect();
        json!({"total":draws.len(),"offset":offset,"items":items})
    }
    fn target(draw: &Draw) -> Option<Target> {
        match &draw.source {
            Source::Node(id, node) => Some(Target::Node(*id, node.clone())),
            Source::Window(k) => Some(Target::Window(k.clone())),
            Source::Grab(k) => Some(Target::Move(k.clone())),
            Source::Orb(k) => Some(Target::Orb(k.clone())),
            Source::Orbit(forward) => Some(Target::Orbit(*forward)),
            Source::Close(k) => Some(Target::Close(k.clone())),
            Source::Minimize(k) => Some(Target::Minimize(k.clone())),
            Source::Curve(k) => Some(Target::Curve(k.clone())),
            Source::Resize(k, left) => Some(Target::Resize(k.clone(), *left)),
            Source::Shadow(_) => None,
        }
    }
    fn capture_frame(&self, c: &Capture) -> Option<Frame> {
        match &c.target {
            Target::Node(id, node) => self
                .peers
                .get(id)
                .and_then(|p| p.nodes.get(node).and_then(|n| self.node_frame(p, n))),
            Target::Window(k) => self.window_frame(k, 0),
            Target::Close(k) => self.companion_frame(k, "close"),
            Target::Minimize(k) => self.companion_frame(k, "minimize"),
            Target::Curve(k) => self.companion_frame(k, "curve"),
            Target::Orb(k) => self.companion_frame(k, "orb"),
            Target::Orbit(forward) => self.orbit.as_ref()?.hints.map(|h| h[usize::from(*forward)]),
            Target::Move(k) => self.companion_frame(k, "grab"),
            Target::Resize(_, _) => c.resize_frame,
        }
    }
    fn hit_local(
        &self,
        frame: Frame,
        xy: [f32; 2],
        distance: f32,
        radius: f32,
        interactive: bool,
    ) -> Option<[f32; 2]> {
        if frame.inside_rounded(xy, radius) {
            return Some(xy);
        }
        if !interactive {
            return None;
        }
        let toward_eye = self
            .horizon_head
            .map(|(eye, _)| sub(eye, frame.point(xy, 0.)));
        let distance = toward_eye.map_or(distance, |v| dot(v, v).sqrt());
        let minimum = xr_spatial_kit::min_ray_target_m(distance);
        let slop = std::array::from_fn::<_, 2, _>(|i| {
            let axis = if i == 0 { frame.right } else { frame.down };
            let projected = toward_eye.map_or(1., |v| {
                (1. - (dot(axis, v) / distance.max(0.001)).powi(2))
                    .max(0.01)
                    .sqrt()
            });
            ((minimum / projected - frame.size[i]).max(0.) * 0.5) * frame.logical[i] / frame.size[i]
        });
        if xy[0] >= -slop[0]
            && xy[1] >= -slop[1]
            && xy[0] <= frame.logical[0] + slop[0]
            && xy[1] <= frame.logical[1] + slop[1]
        {
            Some([
                xy[0].clamp(0.001, frame.logical[0] - 0.001),
                xy[1].clamp(0.001, frame.logical[1] - 0.001),
            ])
        } else {
            None
        }
    }
    // One occlusion/rounding/curve query serves input and visible feedback.
    fn nearest_ray_pick(&self, origin: [f32; 3], direction: [f32; 3]) -> Option<RayPick> {
        let mut pick: Option<RayPick> = None;
        let mut nearest = f32::MAX;
        let mut nearest_direct = false;
        let mut nearest_edge = f32::MAX;
        for draw in self.draws() {
            if matches!(draw.source, Source::Shadow(_)) {
                continue;
            }
            let target = match &draw.source {
                Source::Node(id, node) => {
                    let n = &self.peers[id].nodes[node];
                    if ["Text", "Icon"].contains(&n.kind.as_str()) || n.style_id == "agent.ghost" {
                        continue;
                    }
                    if n.enabled
                        && ["Button", "Slider", "SurfaceReference"].contains(&n.kind.as_str())
                    {
                        Self::target(&draw)
                    } else {
                        // Glass cards and disabled controls occlude pointer input too.
                        None
                    }
                }
                _ => Self::target(&draw),
            };
            let hit_frame = if let Source::Node(id, node) = &draw.source {
                let p = &self.peers[id];
                if p.nodes[node].kind == "Slider" {
                    self.node_frame(p, &p.nodes[node]).unwrap_or(draw.frame)
                } else {
                    draw.frame
                }
            } else {
                draw.frame
            };
            if let Some((xy, t)) = hit_frame.project(origin, direction) {
                let effective = self.hit_local(hit_frame, xy, t, draw.radius, target.is_some());
                let direct = hit_frame.inside_rounded(xy, draw.radius);
                let edge = hit_frame.rounded_distance_m(xy, draw.radius);
                let coplanar = (t - nearest).abs() < 0.0001;
                let better = if coplanar {
                    // A cached panel paints its children over its background at
                    // identical optical depth. Match that panel's paint order,
                    // including disabled widgets which cover the nodes below.
                    let later_in_panel = direct && nearest_direct && match (&draw.source, pick.as_ref().and_then(|p| p.node.as_ref())) {
                        (Source::Node(owner, node), Some((prior_owner, prior))) if owner == prior_owner => {
                            let peer = &self.peers[owner];
                            let current = &peer.nodes[node];
                            let previous = &peer.nodes[prior];
                            self.batches_shell_node(peer, current) && self.batches_shell_node(peer, previous)
                                && self.node_base(peer, current).1 == self.node_base(peer, previous).1
                                && self.node_layout(peer, current).zip(self.node_layout(peer, previous))
                                    .is_some_and(|(a, b)| a.2 >= b.2)
                        }
                        _ => false,
                    };
                    later_in_panel || (direct && !nearest_direct)
                        || (direct == nearest_direct && !direct && edge < nearest_edge)
                } else {
                    t < nearest
                };
                if better && effective.is_some() {
                    let xy = effective.unwrap();
                    nearest = t;
                    nearest_direct = direct;
                    nearest_edge = edge;
                    let companion =
                        (!matches!(draw.source, Source::Node(_, _) | Source::Window(_)))
                            .then(|| draw.id.clone());
                    pick = Some(RayPick {
                        direct,
                        node: match &draw.source {
                            Source::Node(id, n) => Some((*id, n.clone())),
                            _ => None,
                        },
                        target,
                        xy,
                        distance: t,
                        normal: hit_frame.normal_at(xy),
                        companion,
                    });
                }
            }
        }
        pick
    }

    pub(super) fn remember_aim(&mut self, source: &str, aim: Option<([f32; 3], [f32; 3])>) {
        let index = match source {
            "controller_ray:left" => 0,
            "controller_ray:right" => 1,
            "eye_gaze" => 2,
            _ => return,
        };
        self.last_aim[index] = aim;
        if aim.is_none() {
            self.semantic_ray(source, None);
        }
    }

    pub(super) fn refresh_initial_aim(&mut self) {
        let sources = ["controller_ray:left", "controller_ray:right", "eye_gaze"];
        for (source, aim) in sources.into_iter().zip(self.last_aim) {
            let hit = aim.and_then(|(eye, direction)| {
                self.nearest_ray_pick(sub(eye, self.ui_offset), direction)
            });
            self.semantic_ray(source, hit.as_ref().and_then(|pick| {
                pick.target.as_ref().map(|target| (target, pick.xy, pick.distance))
            }));
        }
    }

    pub fn observe_gaze(&mut self, gaze: Option<([f32; 3], [f32; 3])>) {
        self.remember_aim("eye_gaze", gaze);
        self.observe_cognitive_gaze(gaze);
        if !self.semantic_subscribers.is_empty() {
            let pick = gaze.and_then(|(origin, direction)| {
                self.nearest_ray_pick(sub(origin, self.ui_offset), direction)
            });
            self.semantic_ray("eye_gaze", pick.as_ref().and_then(|p| {
                p.target.as_ref().map(|target| (target, p.xy, p.distance))
            }));
        }
    }

    // Project through the fingertip from the eye. This keeps nearer occluders
    // and rounded corners authoritative even after crossing the button plane.
    fn fingertip_button(
        &self,
        tip: [f32; 3],
        axis: [f32; 3],
    ) -> Option<(u64, String, [f32; 2], f32)> {
        let (eye, _) = self.horizon_head?;
        let offset = sub(sub(tip, self.ui_offset), eye);
        let distance = dot(offset, offset).sqrt();
        if !(0.10..0.49).contains(&distance) || dot(axis, axis) < 0.02 * 0.02 {
            return None;
        }
        let direction = scale(offset, distance.recip());
        let hit = self.nearest_ray_pick(eye, direction)?;
        let Target::Node(owner, node) = hit.target? else { return None };
        if owner == super::trusted_gate::PANEL_OWNER || !hit.direct || hit.distance >= 0.45
            || self.peers[&owner].nodes[&node].kind != "Button"
            || dot(axis, hit.normal) > -0.55 * dot(axis, axis).sqrt()
        {
            return None;
        }
        let gap = (distance - hit.distance) * dot(direction, hit.normal);
        (-0.04..=0.055).contains(&gap).then_some((owner, node, hit.xy, gap))
    }

    pub fn poke_button(
        &mut self,
        state: &mut ButtonPoke,
        source: &str,
        tip: [f32; 3],
        axis: [f32; 3],
    ) -> Result<bool> {
        let enabled = self.focused && self.ui_anchor_ready && !self.physical_approval_pending()
            && self.captures.keys().all(|s| state.down && s == source);
        let hit = if enabled { self.fingertip_button(tip, axis) } else { None };
        let same = hit.as_ref().zip(state.target.as_ref())
            .is_some_and(|((owner, node, ..), (id, key))| owner == id && node == key);
        if state.down && (!same || !self.has_pointer_capture(source)) {
            self.cancel_pointer(source, "fingertip left button");
            *state = ButtonPoke::default();
            return Ok(true);
        }
        let Some((owner, node, xy, gap)) = hit else {
            state.target = None;
            return Ok(false);
        };
        let phase = if state.down {
            if gap < 0.014 { return Ok(true); }
            state.down = false;
            "release"
        } else if same && gap <= 0.003 {
            state.down = true;
            "press"
        } else {
            if !same {
                state.target = None;
                if gap >= 0.014 {
                    state.target = Some((owner, node.to_owned()));
                }
            }
            "hover"
        };
        self.pointer(Some((Target::Node(owner, node), xy)), phase, source)?;
        Ok(true)
    }

    /// Unlike a controller wheel, an optical stroke must start on a visible
    /// surface or panel and may never fall through to the focused window.
    pub fn scroll_target(&self, origin: [f32; 3], direction: [f32; 3]) -> Option<ScrollTarget> {
        if !self.ui_anchor_ready
            || !self.focused
            || !self.captures.is_empty()
            || self.physical_approval_pending()
        {
            return None;
        }
        let pick = self.nearest_ray_pick(sub(origin, self.ui_offset), direction)?;
        if let Some(key) = pick.target.as_ref().and_then(|t| self.target_surface(t)) {
            return Some(ScrollTarget::Surface(key));
        }
        pick.node.map(|(owner, node)| ScrollTarget::Panel(owner, node))
    }

    pub fn pointer_target(
        &self,
        source: &str,
        origin: [f32; 3],
        direction: [f32; 3],
    ) -> Option<String> {
        if self.captures.contains_key(source) {
            return Some(format!("capture:{source}"));
        }
        let pick = self.nearest_ray_pick(sub(origin, self.ui_offset), direction)?;
        match pick.target? {
            Target::Node(owner, id) => Some(format!("node:{owner}:{id}")),
            Target::Window(id) => Some(format!("window:{id}")),
            _ => pick.companion,
        }
    }
    pub fn ray_feedback(
        &self,
        origin: [f32; 3],
        direction: [f32; 3],
        source: &str,
    ) -> Option<hyperspace_scene::spatial::RayFeedback> {
        if !self.ui_anchor_ready {
            return None;
        }
        let local_origin = sub(origin, self.ui_offset);
        let (distance, normal, interactive, captured) = if let Some(c) = self.captures.get(source) {
            let frame = self.capture_frame(c)?;
            if let Some(g) = &c.grab {
                (g.distance, frame.normal(), true, true)
            } else {
                let (xy, distance) = frame.project(local_origin, direction)?;
                (distance, frame.normal_at(xy), true, true)
            }
        } else {
            let hit = self.nearest_ray_pick(local_origin, direction);
            if let Some(t) = self.agent_ray_distance(local_origin, direction).filter(|t| {
                !self.physical_approval_pending() && hit.as_ref().is_none_or(|h| *t < h.distance)
            }) {
                let a = self.cognitive_avatar?;
                let n = scale(sub(add(local_origin, scale(direction, t)), a.position), 1. / a.radius_m);
                (t, n, true, false)
            } else {
                let hit = hit?;
                (hit.distance, hit.normal, hit.target.is_some(), false)
            }
        };
        if !distance.is_finite() || distance <= 0. {
            return None;
        }
        Some(hyperspace_scene::spatial::RayFeedback {
            distance_m: distance,
            point_m: add(origin, scale(direction, distance)),
            normal,
            interactive,
            captured,
        })
    }

    /// Page an existing component control only when the ray hits its panel.
    /// The producer remains responsible for bounds/disabled state and content.
    pub fn controller_page_at(
        &mut self,
        source: &str,
        origin: [f32; 3],
        direction: [f32; 3],
        stick: [f32; 2],
    ) -> Result<bool> {
        if !self.focused || !self.ui_anchor_ready || !self.captures.is_empty() {
            return Ok(false);
        }
        if stick[0].abs() >= 0.65
            && stick[0].abs() > stick[1].abs()
            && self.orbit_neighbour(stick[0] > 0.).is_some()
        {
            if !self
                .last_page
                .get(source)
                .is_some_and(|t| t.elapsed() < Duration::from_millis(280))
            {
                self.rotate_orbit(stick[0] > 0.)?;
                self.last_page.insert(source.to_owned(), Instant::now());
            }
            return Ok(true);
        }
        let Some(pick) = self.nearest_ray_pick(sub(origin, self.ui_offset), direction) else {
            return Ok(false);
        };
        let Some((owner, node)) = pick.node else {
            return Ok(false);
        };
        if pick
            .target
            .as_ref()
            .and_then(|t| self.target_surface(t))
            .is_some()
        {
            return Ok(false);
        }
        let axis = if stick[0].abs() >= stick[1].abs() {
            stick[0]
        } else {
            -stick[1]
        };
        if !axis.is_finite()
            || axis.abs() < 0.65
            || self
                .last_page
                .get(source)
                .is_some_and(|t| t.elapsed() < Duration::from_millis(280))
        {
            return Ok(true);
        }
        self.scroll_panel(source, owner, &node, axis)?;
        Ok(true)
    }

    fn scroll_panel(&mut self, source: &str, owner: u64, node: &str, axis: f32) -> Result<()> {
        let peer = &self.peers[&owner];
        let mut parents = BTreeSet::new();
        let mut parent = node;
        for _ in 0..512 {
            if parent == "root" {
                break;
            }
            parents.insert(parent);
            let Some(n) = peer.nodes.get(parent) else {
                break;
            };
            parent = &n.parent_id;
        }
        let id = if axis > 0. {
            xr_spatial_kit::page::NEXT
        } else {
            xr_spatial_kit::page::PREV
        };
        let target = peer.nodes.get(id)
            .filter(|n| {
                n.visible
                    && n.enabled
                    && parents.contains(n.parent_id.as_str())
                    && self.node_frame(peer, n).is_some()
            })
            .map(|n| (n.node_id.clone(), [n.rect[2] * 0.5, n.rect[3] * 0.5]));
        if let Some((node, xy)) = target {
            self.last_page.insert(source.into(), Instant::now());
            for phase in ["press", "release"] {
                self.pointer(Some((Target::Node(owner, node.clone()), xy)), phase, source)?;
            }
        }
        Ok(())
    }

    fn host_pointer_blocked(&self, source: &str) -> bool {
        source == HOST_POINTER_SOURCE
            && !self.captures.contains_key(source)
            && self
                .captures
                .keys()
                .any(|key| key.starts_with("controller_ray:"))
    }

    /// Move the legacy seat to the hovered surface before scrolling. A capture
    /// owns that seat; another hand must not steal its focus or cursor.
    pub fn controller_scroll_at(
        &mut self,
        source: &str,
        origin: [f32; 3],
        direction: [f32; 3],
        delta: [f32; 2],
    ) -> Result<()> {
        ensure!(self.focused, "XR session not focused");
        ensure!(delta.iter().all(|v| v.is_finite()), "invalid scroll delta");
        if !self.ui_anchor_ready
            || self.host_pointer_blocked(source)
            || self.captures.contains_key(source)
            || self.captures.values().any(|c| c.surface.is_some())
        {
            return Ok(());
        }
        let pick = self.nearest_ray_pick(sub(origin, self.ui_offset), direction);
        let hovered = pick
            .as_ref()
            .and_then(|p| p.target.as_ref())
            .and_then(|t| self.target_surface(t));
        // A UI/occluding panel consumes the ray, never scroll a window behind it.
        if let Some(hit) = &pick && hovered.is_none() {
            let axis = if delta[1] != 0. { delta[1] } else { delta[0] };
            if let Some((owner, node)) = &hit.node
                && axis != 0.
                && self.captures.is_empty()
                && !self.last_page.get(source).is_some_and(|t| t.elapsed() < Duration::from_millis(60))
            {
                self.scroll_panel(source, *owner, node, axis)?;
            }
            return Ok(());
        }
        let Some(key) = hovered.clone().or_else(|| self.focus.clone()) else {
            return Ok(());
        };
        let mut payload = json!({"target":key,"dx":delta[0],"dy":delta[1]});
        if let Some(pick) = pick {
            let mut xy = pick.xy;
            if let Some(Target::Node(owner, node)) = &pick.target {
                let n = &self.peers[owner].nodes[node];
                let size = Self::logical(&self.windows[&key]);
                xy = [xy[0] * size[0] / n.rect[2], xy[1] * size[1] / n.rect[3]];
            }
            payload["x"] = json!(xy[0]);
            payload["y"] = json!(xy[1]);
        }
        if self.focus.as_ref() != Some(&key) {
            self.set_focus(Some(key))?;
        }
        if let Some(old) = &self.pending_scroll {
            if old["target"] == payload["target"] {
                for axis in ["dx", "dy"] {
                    payload[axis] = json!(
                        (old[axis].as_f64().unwrap_or(0.) + payload[axis].as_f64().unwrap_or(0.))
                            .clamp(-1200., 1200.)
                    );
                }
            }
        }
        self.pending_scroll = Some(payload);
        if self.focus_applied {
            self.flush_pending_surface_input()?;
        }
        Ok(())
    }

    pub fn ray(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        phase: &str,
        source: &str,
    ) -> Result<()> {
        self.ray_action(origin, direction, phase, source, 272, false)
    }

    /// Virtual ray gestures only dismiss the rehearsal panel. They never enter
    /// the physical select path or touch a pending protected operation.
    pub fn replay_ray(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        phase: &str,
        source: &str,
    ) -> Result<()> {
        ensure!(self.debug, "virtual input requires an isolated desktop");
        if self.peers.contains_key(&super::trusted_gate::PANEL_OWNER) {
            if phase == "release" {
                let hit = self.nearest_ray_pick(sub(origin, self.ui_offset), direction);
                if let Some(Target::Node(super::trusted_gate::PANEL_OWNER, id)) =
                    hit.and_then(|h| h.target)
                {
                    self.rehearsal_hit(&id);
                }
            }
            return Ok(());
        }
        self.ray(origin, direction, phase, source)
    }

    /// Local physical shortcut. The protected gate owns the seat until dismissed.
    pub fn summon_agent(&mut self) -> Result<()> {
        if self.focused && self.ui_anchor_ready && !self.physical_approval_pending() {
            self.window_intent(json!({"intent":"launch","app_id":"org.openkylin.Zhiwei.desktop"}))?;
        }
        Ok(())
    }

    fn agent_ray_distance(&self, origin: [f32; 3], direction: [f32; 3]) -> Option<f32> {
        if self.opaque_session.is_some() { return None; }
        let avatar = self.cognitive_avatar?;
        let offset = sub(avatar.position, origin);
        let along = dot(offset, direction);
        let disc = avatar.radius_m.powi(2) - dot(offset, offset) + along * along;
        (along > 0. && disc >= 0.).then(|| (along - disc.sqrt()).max(0.))
    }

    pub fn hovered_control(&self, source: &str) -> Option<&(u64, String)> {
        self.hovers.get(source)
    }

    /// Called by the compositor's action bindings, never from component IPC.
    pub fn ray_controller_select(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        phase: &str,
        source: &str,
    ) -> Result<()> {
        if self.trusted_controller_seat && self.physical_approval_pending() {
            let pick = self.nearest_ray_pick(sub(origin, self.ui_offset), direction);
            let target = match pick.as_ref().and_then(|hit| hit.target.as_ref()) {
                Some(Target::Node(super::trusted_gate::PANEL_OWNER, id)) => Some(id.as_str()),
                _ => None,
            };
            return self.trusted_snapshot_controller_hit(target, phase, source);
        }
        if phase == "press" && self.trusted_controller_seat {
            let local = sub(origin, self.ui_offset);
            if let Some(distance) = self.agent_ray_distance(local, direction) {
                if self.nearest_ray_pick(local, direction).is_none_or(|hit| distance < hit.distance) {
                    self.summon_agent()?;
                    self.application_feedback.insert(source.into(), (Instant::now(), 0.35, 20));
                    return Ok(());
                }
            }
        }
        self.ray(origin, direction, phase, source)
    }
    pub fn ray_button(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        phase: &str,
        source: &str,
        button: u32,
    ) -> Result<()> {
        self.ray_action(origin, direction, phase, source, button, false)
    }
    pub fn ray_squeeze(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        phase: &str,
        source: &str,
    ) -> Result<()> {
        self.ray_action(origin, direction, phase, source, 272, true)
    }
    fn ray_action(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        phase: &str,
        source: &str,
        button: u32,
        squeeze: bool,
    ) -> Result<()> {
        ensure!(
            [272, 273, 274].contains(&button),
            "unsupported mouse button"
        );
        ensure!(
            ["hover", "press", "drag", "release"].contains(&phase),
            "unknown pointer phase"
        );
        if !self.ui_anchor_ready || !self.focused {
            return Ok(());
        }
        if self.host_pointer_blocked(source) {
            return Ok(());
        }
        if ["drag", "release"].contains(&phase) && !self.captures.contains_key(source) {
            return Ok(());
        }
        if self
            .captures
            .get(source)
            .is_some_and(|c| c.button != button)
        {
            return Ok(());
        }
        self.pointer_ray = Some(direction);
        let origin = sub(origin, self.ui_offset);
        if let Some(c) = self.captures.get(source).cloned() {
            if phase != "press" && phase != "hover" {
                if let Target::Move(ref key) = c.target {
                    self.update_grab(source, key, origin, direction);
                    return self.pointer_button(Some((c.target, c.start)), phase, source, c.button);
                }
                if let Some(frame) = self.capture_frame(&c) {
                    if let Some((xy, distance)) = frame.project(origin, direction) {
                        let xy = if matches!(c.target, Target::Resize(..)) {
                            xy
                        } else {
                            self.hit_local(frame, xy, distance, 0., true).unwrap_or(xy)
                        };
                        return self.pointer_button(Some((c.target, xy)), phase, source, c.button);
                    }
                }
                // Even if the ray no longer intersects, release the actual
                // capture owner; never redirect a release to a different node.
                return self.pointer_button(None, phase, source, c.button);
            }
        }
        let pick = self.nearest_ray_pick(origin, direction);
        if pick.as_ref().is_some_and(|pick| {
            matches!(
                pick.target,
                Some(Target::Node(super::trusted_gate::PANEL_OWNER, _))
            )
        }) {
            return Ok(());
        }
        if phase == "hover" || phase == "press" {
            self.remember_aim(source, Some((origin, direction)));
        }
        if (phase == "hover" || phase == "press") && !self.semantic_subscribers.is_empty() {
            self.semantic_ray(
                source,
                pick.as_ref()
                    .and_then(|p| p.target.as_ref().map(|target| (target, p.xy, p.distance))),
            );
        }
        let grabbable = (phase == "press")
            .then(|| {
                let hit = pick.as_ref()?;
                if let Some((id, node)) = &hit.node {
                    let p = self.peers.get(id)?;
                    let (_, key) = self.node_base(p, p.nodes.get(node)?);
                    if self.managed_panel(&key).is_some() {
                        return Some(key);
                    }
                }
                let target = hit.target.as_ref()?;
                if let Target::Move(k) | Target::Orb(k) = target {
                    if self.managed_panel(k).is_some() {
                        return Some(k.clone());
                    }
                }
                self.grabbable_window(target)
            })
            .flatten();
        let pick_xy = pick.as_ref().map(|p| p.xy);
        let grab_point = pick
            .as_ref()
            .map(|p| (p.distance, add(origin, scale(direction, p.distance))));
        let (mut hit, hover_companion) = pick
            .map(|p| (p.target.map(|t| (t, p.xy)), p.companion))
            .unwrap_or((None, None));
        if phase == "press" {
            let join_grab = grabbable.as_ref().is_some_and(|k| {
                self.captures
                    .values()
                    .any(|c| matches!(&c.target, Target::Move(other) if other == k))
            });
            if squeeze || (button == 272 && join_grab) {
                hit = grabbable
                    .zip(pick_xy)
                    .map(|(key, xy)| (Target::Move(key), xy));
            } else if button != 272 {
                hit = hit.filter(|(t, _)| self.target_surface(t).is_some());
            }
        }
        if phase == "hover" {
            if let Some(k) = self.expanded_orbs.get(source) {
                let within = self.companion_frame(k, "orb").is_some_and(|f| {
                    let region = f.rect([-124., -6., 156., 40.], 0.);
                    region
                        .project(origin, direction)
                        .is_some_and(|(xy, _)| region.inside(xy))
                });
                if !within {
                    self.expanded_orbs.remove(source);
                    self.dirty = true;
                }
            }
            if self.companion_hovers.get(source) != hover_companion.as_ref() {
                if let Some(v) = hover_companion {
                    self.companion_hovers.insert(source.into(), v);
                } else {
                    self.companion_hovers.remove(source);
                }
                self.dirty = true;
            }
            if !matches!(&hit, Some((Target::Node(_, _), _)))
                && self.hovers.remove(source).is_some()
            {
                self.dirty = true;
            }
        }
        if phase == "press"
            && hit
                .as_ref()
                .and_then(|(t, _)| self.target_surface(t))
                .is_none()
        {
            self.last_clicks.remove(source);
        }
        self.pointer_button(hit, phase, source, button)?;
        if source == HOST_POINTER_SOURCE {
            self.host_pointer_visible = true;
        } else if source.starts_with("controller_ray:")
            && phase == "press"
            && self.captures.contains_key(source)
            && !self.captures.contains_key(HOST_POINTER_SOURCE)
        {
            self.host_pointer_visible = false;
        }
        if phase == "press" {
            if let Some((distance, point)) = grab_point {
                let key = self.captures.get(source).and_then(|c| {
                    if let Target::Move(k) = &c.target {
                        Some(k.clone())
                    } else {
                        None
                    }
                });
                if let Some(key) = key {
                    if let Some(f) = self.manipulation_frame(&key) {
                        let delta = sub(point, f.position);
                        let local_anchor = [
                            dot(delta, f.right),
                            dot(delta, f.down),
                            dot(delta, f.normal()),
                        ];
                        self.captures.get_mut(source).unwrap().grab = Some(Grab {
                            distance,
                            point,
                            local_anchor,
                        });
                        let grabs: Vec<_> = self
                            .captures
                            .values()
                            .filter(|c| matches!(&c.target,Target::Move(k) if k==&key))
                            .filter_map(|c| c.grab.as_ref())
                            .collect();
                        if grabs.len() == 2 {
                            let span = dot(
                                sub(grabs[0].point, grabs[1].point),
                                sub(grabs[0].point, grabs[1].point),
                            )
                            .sqrt();
                            if span > 0.02 {
                                self.bimanual.insert(
                                    key.clone(),
                                    Bimanual {
                                        span,
                                        size: f.size,
                                        logical: f.logical,
                                        anchor: scale(
                                            add(grabs[0].local_anchor, grabs[1].local_anchor),
                                            0.5,
                                        ),
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn uniform_scale_bounds(size: [f32; 2], logical: [f32; 2]) -> (f32, f32) {
        let min = (0.3 / size[0])
            .max(0.2 / size[1])
            .max(160. / logical[0])
            .max(120. / logical[1]);
        let max = (3. / size[0])
            .min(2.5 / size[1])
            .min(2048. / logical[0])
            .min(1536. / logical[1]);
        (min.min(max), max)
    }
    pub(super) fn resize_companion(&mut self, key: &str, left: bool, c: &Capture, xy: [f32; 2]) {
        let Some(current) = self.manipulation_frame(key) else {
            return;
        };
        let delta = [
            (xy[0] - c.start[0]) * if left { -1. } else { 1. },
            xy[1] - c.start[1],
        ];
        let size = if Self::panel_key(key).is_some() {
            // Virtual keys keep their proportions and their logical layout.
            let (min, max) = Self::uniform_scale_bounds(c.size, c.logical);
            let weight = c.size.map(|v| v * v);
            let factor = (1.
                + (delta[0] / c.logical[0] * weight[0] + delta[1] / c.logical[1] * weight[1])
                    / (weight[0] + weight[1]))
                .clamp(min, max);
            c.size.map(|v| v * factor)
        } else {
            [
                c.size[0] * (c.logical[0] + delta[0]).clamp(160., 2048.).round() / c.logical[0],
                c.size[1] * (c.logical[1] + delta[1]).clamp(120., 1536.).round() / c.logical[1],
            ]
        };
        // Keep the opposite top corner anchored, with the same chord correction as a window.
        let half = WINDOW_ARC / 2.;
        let (arc_x, arc_z) = if current.curve > 0. {
            (half.sin() / half, (1. - half.cos()) / (2. * half))
        } else {
            (1., 0.)
        };
        let f = Frame::new(c.position, c.size, c.logical, c.resize_rotation);
        let dx = size[0] - c.size[0];
        let offset = add(
            scale(f.right, dx * if left { -0.5 } else { 0.5 } * arc_x),
            add(
                scale(f.down, (size[1] - c.size[1]) * 0.5),
                scale(f.normal(), -dx * arc_z),
            ),
        );
        let position = add(c.position, offset);
        let rotation = self.horizon_head.map_or(c.resize_rotation, |(eye, _)| {
            hyperspace_scene::spatial::user_facing(position, eye)
        });
        self.set_manipulation_geometry(key, position, size, rotation);
    }
    pub(super) fn commit_window_resize(
        &mut self,
        key: &str,
        logical: [f32; 2],
        size: [f32; 2],
    ) -> Result<()> {
        if let Some(w) = self.windows.get(key) {
            let pixels: [u32; 2] =
                std::array::from_fn(|i| (logical[i] * w.size[i] / size[i]).round() as u32);
            self.window_intent(
                json!({"intent":"resize", "surface_id":w.state["surface_id"],
                "window_server_generation":w.state["window_server_generation"],
                "width":pixels[0], "height":pixels[1]}),
            )?;
            self.changed();
        }
        Ok(())
    }
    pub(super) fn finish_grab(&mut self, key: &str, commit: bool) -> Result<()> {
        if let Some(b) = self.bimanual.remove(key) {
            if commit {
                self.commit_window_resize(key, b.logical, b.size)?;
            }
        }
        let Some(f) = self.manipulation_frame(key) else {
            return Ok(());
        };
        for c in self
            .captures
            .values_mut()
            .filter(|c| matches!(&c.target,Target::Move(k) if k==key))
        {
            if let Some(g) = c.grab.as_mut() {
                let delta = sub(g.point, f.position);
                g.local_anchor = [
                    dot(delta, f.right),
                    dot(delta, f.down),
                    dot(delta, f.normal()),
                ];
            }
        }
        Ok(())
    }
    /// Joystick Y changes reach while physical controller translation naturally
    /// pushes/pulls the grab point. Bounds refer to distance from the eyes.
    pub fn grab_depth(&mut self, source: &str, delta: f32) -> bool {
        if let Some(g) = self.captures.get_mut(source).and_then(|c| c.grab.as_mut()) {
            g.distance = (g.distance + delta).clamp(0.1, 5.);
            true
        } else {
            false
        }
    }
    fn update_grab(&mut self, source: &str, key: &str, origin: [f32; 3], direction: [f32; 3]) {
        let Some((eye, _)) = self.horizon_head else {
            return;
        };
        let Some(g) = self.captures.get_mut(source).and_then(|c| c.grab.as_mut()) else {
            return;
        };
        g.point = add(origin, scale(direction, g.distance));
        let mut point = g.point;
        let mut anchor = g.local_anchor;
        let Some(frame) = self.manipulation_frame(key) else {
            return;
        };
        let mut size = frame.size;
        if let Some(b) = self.bimanual.get(key) {
            let grabs: Vec<_> = self
                .captures
                .values()
                .filter(|c| matches!(&c.target,Target::Move(k) if k==key))
                .filter_map(|c| c.grab.as_ref())
                .collect();
            if grabs.len() == 2 {
                let d = sub(grabs[0].point, grabs[1].point);
                let (min, max) = Self::uniform_scale_bounds(b.size, b.logical);
                let ratio = (dot(d, d).sqrt() / b.span).clamp(min, max);
                point = scale(add(grabs[0].point, grabs[1].point), 0.5);
                anchor = scale(b.anchor, ratio);
                size = b.size.map(|v| v * ratio);
            }
        }
        let mut position = frame.position;
        for _ in 0..3 {
            let rotation = hyperspace_scene::spatial::user_facing(position, eye);
            let f = Frame::new(position, size, [1.; 2], rotation);
            position = sub(
                point,
                add(
                    scale(f.right, anchor[0]),
                    add(scale(f.down, anchor[1]), scale(f.normal(), anchor[2])),
                ),
            );
        }
        let delta = sub(position, eye);
        let distance = dot(delta, delta).sqrt();
        if distance < 0.0001 {
            return;
        }
        let position = add(eye, scale(delta, distance.clamp(0.6, 4.) / distance));
        self.set_manipulation_geometry(
            key,
            position,
            size,
            hyperspace_scene::spatial::user_facing(position, eye),
        );
    }
}
