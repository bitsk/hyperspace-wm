// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::motion::WindowMotion;
use hyperspace_scene::spatial::{dot, horizon_spawn, sub};
use xr_component_ipc::{
    CognitiveOrbitCard, CognitiveOrbitDelta, SemanticFocus, SemanticTargetKind, SemanticWindow,
    contrast::generated_scheme,
};
use xr_spatial_kit::Widget;

const SEMANTIC_INTERVAL: Duration = Duration::from_millis(200);
const ORBIT_ROOT: &str = "agent-orbit-card";

struct LayoutUpdate {
    key: String,
    motion: WindowMotion,
    size: [f32; 2],
}

fn surface_id(key: &str) -> String {
    format!("surface-{}", key.replace(':', "."))
}

fn window_summary(key: &str, window: &Window) -> SemanticWindow {
    let field = |name: &str| {
        window.state[name]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().filter(|c| !c.is_control()).take(96).collect())
    };
    SemanticWindow {
        surface_id: surface_id(key),
        app_id: field("app_id"),
        title: field("title"),
    }
}

fn pointer(source: &str) -> Option<SemanticPointer> {
    match source {
        "controller_ray:left" => Some(SemanticPointer::Left),
        "controller_ray:right" => Some(SemanticPointer::Right),
        "eye_gaze" => Some(SemanticPointer::Gaze),
        _ => None,
    }
}

impl Desktop {
    pub(super) fn upsert_passive_orbit(
        &mut self,
        peer: &mut Peer,
        card: CognitiveOrbitCard,
    ) -> Result<()> {
        ensure!(
            peer.passive_orbit_surface.is_none()
                && !self
                    .peers
                    .values()
                    .any(|p| p.passive_orbit_surface.is_some()),
            "an OrbitCard already owns the passive companion slot"
        );
        ensure!(
            card.surface_id
                .starts_with(|c: char| c.is_ascii_alphanumeric())
                && card.surface_id.len() <= 96
                && card
                    .surface_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid OrbitCard surface id"
        );
        let rows = if card.compact { 1 } else { 4 };
        ensure!(
            !card.lines.is_empty()
                && card.lines.len() <= rows
                && card.lines.iter().all(|line| valid_status_text(line)),
            "OrbitCard lines exceed preset capacity or bounds"
        );
        let (eye, orientation) = self
            .horizon_head
            .context("valid binocular head pose required for OrbitCard")?;
        let half_fov = self.cognitive_fov().context("display FOV unavailable")? * 0.5;
        let distance = 1.5;
        let compact = card.compact || half_fov < 25.;
        ensure!(
            !compact || card.lines.len() == 1,
            "narrow viewing aperture requires one OrbitCard line"
        );
        let logical: [f32; 2] = if compact { [240., 56.] } else { [300., 168.] };
        let size = logical.map(|px| px / 1_000.);
        let half_width = (size[0] * 0.5 / distance).atan().to_degrees();
        let half_height = (size[1] * 0.5 / distance).atan().to_degrees();
        let yaw_edge = (half_fov - half_width - 1.).min(35.);
        ensure!(
            yaw_edge >= half_width + 3.,
            "display aperture has no passive companion slot"
        );
        let forward = sub(horizon_spawn(eye, orientation, 0., 0., 1.), eye);
        let right = [-forward[2], 0., forward[0]];
        let occupied = self
            .windows
            .values()
            .filter(|w| self.visible_window(w))
            .map(|w| {
                let v = sub(w.position, eye);
                let x = dot(v, right);
                let z = dot(v, forward);
                let yaw = (-x).atan2(z).to_degrees();
                let pitch = v[1].atan2(x.hypot(z)).to_degrees();
                let radius = w.size[0].hypot(w.size[1]) * 0.5;
                let angle = (radius / dot(v, v).sqrt()).min(1.).asin().to_degrees();
                (yaw, pitch, angle)
            })
            .collect::<Vec<_>>();
        let (yaw, pitch) = [-yaw_edge, yaw_edge]
            .into_iter()
            .flat_map(|yaw| [6., -23.].into_iter().map(move |pitch| (yaw, pitch)))
            .find(|&(yaw, pitch)| {
                occupied.iter().all(|&(x, y, angle)| {
                    (yaw - x).abs() >= angle + half_width + 3.
                        || (pitch - y).abs() >= angle + half_height + 3.
                })
            })
            .context("no unobstructed passive companion slot")?;

        let root = Widget::horizon_panel(ORBIT_ROOT, logical, size, yaw, pitch, distance);
        let background = Widget::card(
            "agent-orbit-background",
            [0., 0., logical[0], logical[1]],
            "panel.background",
        )
        .parent(ORBIT_ROOT);
        let mut nodes = [root, background]
            .into_iter()
            .map(|widget| serde_json::from_value::<Node>(widget.upsert()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (index, line) in card.lines.iter().enumerate() {
            let rect = [14., 11. + 37. * index as f32, logical[0] - 28., 34.];
            let widget =
                Widget::text(&orbit_line(index), rect, line, "text.primary").parent(ORBIT_ROOT);
            nodes.push(serde_json::from_value(widget.upsert())?);
        }
        peer.nodes = nodes
            .into_iter()
            .map(|node| (node.node_id.clone(), node))
            .collect();
        Self::freeze_spawn_frames(peer, (eye, orientation));
        peer.passive_orbit_surface = Some(card.surface_id);
        self.changed();
        Ok(())
    }

    pub(super) fn patch_passive_orbit(
        &mut self,
        peer: &mut Peer,
        delta: CognitiveOrbitDelta,
    ) -> Result<()> {
        ensure!(
            peer.passive_orbit_surface.as_ref() == Some(&delta.surface_id),
            "OrbitCard is not owned by this connection"
        );
        ensure!(
            !delta.updates.is_empty() && delta.updates.len() <= 4,
            "invalid OrbitCard update count"
        );
        let mut changes = BTreeMap::new();
        for (index, text) in delta.updates {
            let key = orbit_line(index);
            ensure!(
                peer.nodes.contains_key(&key) && valid_status_text(&text),
                "invalid OrbitCard line update"
            );
            ensure!(
                changes.insert(key, text).is_none(),
                "duplicate OrbitCard line update"
            );
        }
        for (key, text) in changes {
            let node = peer.nodes.get_mut(&key).expect("known OrbitCard line");
            if node.text != text {
                node.text = text;
                self.changed();
            }
        }
        Ok(())
    }

    pub fn aether_theme(&self) -> Option<&AetherTheme> {
        self.aether_theme.as_ref()
    }

    pub fn aether_restore_serial(&self) -> u64 {
        self.aether_restore_serial
    }

    pub fn configure_aether(
        &mut self,
        initial: AetherTheme,
        supported: &[AetherPreset],
        generated: bool,
    ) -> Result<()> {
        ensure!(
            self.aether_theme.is_none(),
            "Aether renderer already configured"
        );
        self.aether_presets = supported.to_vec();
        self.aether_generated = generated;
        self.validate_aether_theme(&initial)?;
        self.publish_aether_theme(initial);
        Ok(())
    }

    fn validate_aether_theme(&self, theme: &AetherTheme) -> Result<()> {
        match theme {
            AetherTheme::Official { id } => ensure!(
                self.aether_presets.contains(id),
                "Aether preset {} is unavailable on the active renderer",
                id.id()
            ),
            AetherTheme::Generated {
                id,
                block,
                color_scheme,
            } => {
                ensure!(
                    self.aether_generated,
                    "active renderer cannot display generated themes"
                );
                ensure!(
                    id.starts_with("aether.generated.")
                        && id.len() <= 96
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
                    "invalid generated Aether identifier"
                );
                ensure!(
                    block
                        .sky
                        .iter()
                        .flatten()
                        .chain(&block.glass)
                        .chain(&block.foreground)
                        .chain(&block.accent)
                        .all(|c| (0. ..=1.).contains(c))
                        && (-90. ..=90.).contains(&block.optics[0])
                        && (0. ..360.).contains(&block.optics[1])
                        && (0. ..=0.32).contains(&block.optics[2])
                        && block.optics[3] == 0.,
                    "invalid compiled Aether uniform block"
                );
                ensure!(
                    generated_scheme(block) == Some(*color_scheme),
                    "generated Aether theme fails APCA 75 or has the wrong color scheme"
                );
            }
        }
        Ok(())
    }

    pub(super) fn publish_aether_theme(&mut self, theme: AetherTheme) {
        self.broadcast("AetherThemeChanged", json!(&theme));
        self.aether_theme = Some(theme);
        self.semantic_dirty = true;
    }

    pub(super) fn semantic_scene(&self) -> SemanticScene {
        let focused_target = self.focus.as_ref().map(|key| {
            let window = window_summary(key, &self.windows[key]);
            SemanticFocus {
                surface_id: window.surface_id,
                app_id: window.app_id,
                title: window.title,
                focus_epoch: self.focus_epoch,
            }
        });
        let windows = self
            .windows
            .iter()
            .filter(|(_, w)| {
                !w.minimized
                    && w.state["mapped"] == true
                    && w.state["workspace"] == self.workspace
                    && w.has_window_controls()
                    && w.state["parent_surface_id"].is_null()
            })
            .map(|(key, w)| window_summary(key, w))
            .collect();
        SemanticScene {
            aether_theme: self
                .aether_theme
                .as_ref()
                .map(|theme| theme.id().to_owned()),
            active_workspace: self.workspace,
            focused_target,
            windows,
            ray_targets: self
                .semantic_rays
                .values()
                .filter(|hit| match hit.target_kind {
                    SemanticTargetKind::Surface => {
                        self.windows.keys().any(|key| surface_id(key) == hit.id)
                    }
                    SemanticTargetKind::Widget => true,
                })
                .cloned()
                .collect(),
            horizontal_fov_deg: self.cognitive_fov(),
        }
    }

    pub(super) fn cognitive_fov(&self) -> Option<f32> {
        self.view_bounds
            .map(|[left, right]| right.min(-left) * 2.)
            .filter(|width| *width > 0.)
    }

    pub(super) fn publish_semantic_scene(&mut self) -> Result<()> {
        if self.semantic_subscribers.is_empty() || !self.semantic_dirty {
            return Ok(());
        }
        let (sent, previous) = self
            .semantic_sent
            .as_ref()
            .expect("subscriber has initial scene");
        let now = Instant::now();
        if now.duration_since(*sent) < SEMANTIC_INTERVAL {
            return Ok(());
        }
        self.semantic_dirty = false;
        let scene = self.semantic_scene();
        let ray_changed = |(current, old): (&SemanticRay, &SemanticRay)| {
            current.pointer_id != old.pointer_id
                || current.target_kind != old.target_kind
                || current.id != old.id
                || current
                    .local_px
                    .iter()
                    .zip(old.local_px)
                    .any(|(x, y)| x.abs_diff(y) >= 4)
                || (current.distance_m - old.distance_m).abs() >= 0.02
        };
        if scene.aether_theme == previous.aether_theme
            && scene.active_workspace == previous.active_workspace
            && scene.horizontal_fov_deg == previous.horizontal_fov_deg
            && scene.focused_target == previous.focused_target
            && scene.windows == previous.windows
            && scene.ray_targets.len() == previous.ray_targets.len()
            && !scene
                .ray_targets
                .iter()
                .zip(&previous.ray_targets)
                .any(ray_changed)
        {
            return Ok(());
        }
        let payload = json!(&scene);
        let lost: Vec<_> = self
            .semantic_subscribers
            .iter()
            .filter_map(|id| {
                let peer = &self.peers[id];
                match peer.send_event(&self.session, "SemanticScene", payload.clone()) {
                    Ok(_) => None,
                    Err(error) => {
                        eprintln!("XR_SEMANTIC_SUBSCRIBER_DISCONNECTED peer={id} {error:#}");
                        Some(*id)
                    }
                }
            })
            .collect();
        self.semantic_sent = Some((now, scene));
        for id in lost {
            let peer = self
                .peers
                .remove(&id)
                .expect("semantic subscriber is a connected peer");
            self.disconnect(&peer)?;
        }
        Ok(())
    }

    pub(super) fn semantic_ray(&mut self, source: &str, hit: Option<(&Target, [f32; 2], f32)>) {
        if self.semantic_subscribers.is_empty() {
            return;
        }
        let Some(pointer_id) = pointer(source) else {
            return;
        };
        let ray = hit.and_then(|(target, xy, distance_m)| {
            let (target_kind, id) = if let Some(key) = self.target_surface(target) {
                (SemanticTargetKind::Surface, surface_id(&key))
            } else if let Target::Node(owner, node) = target {
                (SemanticTargetKind::Widget, format!("widget-{owner}.{node}"))
            } else {
                return None;
            };
            Some(SemanticRay {
                pointer_id,
                target_kind,
                id,
                local_px: xy.map(|v| v as u32),
                distance_m,
            })
        });
        if let Some(ray) = ray {
            if self.semantic_rays.get(&pointer_id) != Some(&ray) {
                self.semantic_rays.insert(pointer_id, ray);
                self.semantic_dirty = true;
            }
        } else {
            self.semantic_dirty |= self.semantic_rays.remove(&pointer_id).is_some();
        }
    }

    pub(super) fn apply_cognitive_transaction(
        &mut self,
        transaction: CognitiveTransaction,
    ) -> Result<()> {
        ensure!(
            !transaction.placements.is_empty() || transaction.theme.is_some(),
            "empty cognitive transaction"
        );
        let mut theme = None;
        if let Some(new) = transaction.theme {
            self.validate_aether_theme(&new)?;
            let current = self
                .aether_theme
                .as_ref()
                .context("no active Aether renderer")?;
            if &new != current {
                theme = Some((current.clone(), new));
            }
        }
        let mut next = Vec::with_capacity(transaction.placements.len());
        if !transaction.placements.is_empty() {
            let (eye, orientation) = self
                .horizon_head
                .context("valid binocular head pose required for placement")?;
            let [left, right] = self
                .view_bounds
                .context("display FOV has not been negotiated")?;
            ensure!(
                transaction.placements.len() <= 3,
                "layout has more than three targets"
            );
            ensure!(
                self.orbit.is_none(),
                "window placement is owned by the narrow-view orbit"
            );
            let mut intervals = Vec::new();
            for (index, entry) in transaction.placements.into_iter().enumerate() {
                let key = self
                    .windows
                    .keys()
                    .find(|key| surface_id(key) == entry.target)
                    .context("unknown_surface")?;
                let w = &self.windows[key];
                ensure!(
                    self.visible_window(w)
                        && w.has_window_controls()
                        && w.state["parent_surface_id"].is_null()
                        && !self.captures.values().any(|c| {
                            c.target.companion_key() == Some(key.as_str())
                                || c.surface.as_ref() == Some(key)
                        }),
                    "layout requires an available toplevel in the active workspace"
                );
                ensure!(
                    !next.iter().any(|update: &LayoutUpdate| update.key == *key),
                    "duplicate surface in layout"
                );
                let pose = entry.pose;
                let half_width = entry.width_deg * 0.5;
                ensure!(
                    (-35. ..=35.).contains(&pose.yaw_deg)
                        && (-25. ..=10.).contains(&pose.pitch_deg)
                        && (0.6..=10.).contains(&pose.distance_m)
                        && (2.2..=60.).contains(&entry.width_deg)
                        && entry.start_ms == index as u32 * 40
                        && entry.visible
                        && pose.yaw_deg - half_width >= left - 0.001
                        && pose.yaw_deg + half_width <= right + 0.001,
                    "layout target is outside comfortable display bounds"
                );
                intervals.push([pose.yaw_deg - half_width, pose.yaw_deg + half_width]);
                let distance = pose.distance_m.max(0.600_001);
                let position =
                    horizon_spawn(eye, orientation, -pose.yaw_deg, pose.pitch_deg, distance);
                let width = 2. * distance * half_width.to_radians().tan();
                let logical = Self::logical(w);
                let size = [width, width * logical[1] / logical[0]];
                let motion = WindowMotion::new(eye, w.position, position)?
                    .with_delay(Duration::from_millis(u64::from(entry.start_ms)));
                next.push(LayoutUpdate {
                    key: key.to_owned(),
                    motion,
                    size,
                });
            }
            intervals.sort_by(|a, b| a[0].total_cmp(&b[0]));
            ensure!(
                intervals.windows(2).all(|p| p[1][0] - p[0][1] >= 2.999),
                "layout has less than 3 degrees between targets"
            );
        }
        if next.is_empty() && theme.is_none() {
            return Ok(());
        }
        let mut undo = SpatialUndo {
            placements: BTreeMap::new(),
            geometry: BTreeMap::new(),
            theme: theme.as_ref().map(|(old, _)| old.clone()),
        };
        for update in next {
            let key = update.key;
            let w = self
                .windows
                .get_mut(&key)
                .expect("layout validation keeps window identity");
            undo.placements.insert(
                key.clone(),
                PreviousPlacement {
                    position: w.position,
                    rotation: w.rotation,
                    placed: w.placed,
                    motion: self.moves.remove(&key),
                },
            );
            undo.geometry.insert(key.clone(), w.size);
            w.size = update.size;
            self.moves.insert(key, update.motion);
        }
        self.undo.0.push(undo);
        self.changed();
        if let Some((_, new)) = theme {
            self.publish_aether_theme(new);
        }
        Ok(())
    }
}

fn orbit_line(index: usize) -> String {
    format!("agent-orbit-line-{index}")
}

fn valid_status_text(text: &str) -> bool {
    text.len() <= 256 && !text.chars().any(char::is_control)
}
