// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::motion::WindowMotion;
use hyperspace_scene::spatial::horizon_spawn;
use sha2::{Digest, Sha256};
use xr_component_ipc::{
    SemanticFocus, SemanticTargetKind, SemanticWindow, contrast::generated_scheme,
};

const SEMANTIC_INTERVAL: Duration = Duration::from_millis(200);

struct LayoutUpdate {
    key: String,
    motion: WindowMotion,
    size: [f32; 2],
}

pub(super) fn surface_id(key: &str) -> String {
    format!("surface-{}", key.replace(':', "."))
}

// Scene node names can contain separators, Unicode, or more than 96 bytes.
fn semantic_widget_id(owner: u64, node: &str) -> String {
    let digest = Sha256::digest(node.as_bytes());
    format!("widget-{owner}.{digest:x}")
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
        let first = self.aether_theme.is_none();
        self.aether_theme = Some(theme);
        self.aether_revision = self.aether_revision.wrapping_add(1);
        self.palette_pending = true;
        self.dirty = true; // Move the cover outline as soon as the selection changes.
        if first || !self.scan_controls_appearance {
            self.finish_aether_transition(self.aether_revision);
        }
        self.semantic_dirty = true;
    }

    pub fn synchronize_appearance_with_scan(&mut self) {
        self.scan_controls_appearance = true;
    }

    pub fn aether_revision(&self) -> u64 {
        self.aether_revision
    }

    /// Publish the client appearance once the matching panorama has finished
    /// blending. A late scan from a superseded transition cannot repaint clients.
    pub fn finish_aether_transition(&mut self, revision: u64) {
        if self.palette_pending && revision == self.aether_revision {
            self.palette_pending = false;
            self.update_shell_palette();
            self.broadcast("AetherThemeChanged", json!(&self.aether_theme));
        }
    }

    pub fn set_passthrough_dim(&mut self, dim: bool) {
        if self.dim_passthrough != dim {
            self.dim_passthrough = dim;
            if !self.palette_pending && matches!(self.aether_theme, Some(AetherTheme::Official { id: AetherPreset::Lingtou })) {
                self.update_shell_palette();
            }
        }
    }

    fn update_shell_palette(&mut self) {
        let Some(theme) = &self.aether_theme else { return };
        let block = match theme {
            AetherTheme::Official { id } => id.uniform(),
            AetherTheme::Generated { block, .. } => *block,
        };
        let dark = theme.color_scheme().map_or(self.dim_passthrough, |s|
            s == xr_component_ipc::AetherColorScheme::Dark);
        use xr_component_ipc::AetherColorScheme::{Dark, Light};
        let scheme = Some(if dark { Dark } else { Light });
        if self.settled_scheme != scheme {
            self.settled_scheme = scheme;
            self.broadcast("AetherColorScheme", json!(scheme));
        }
        let palette = Theme::from_aether(block.glass, block.accent, dark);
        if palette.colours != self.shell_theme.colours {
            self.shell_theme = Arc::new(palette);
            self.palette_revision += 1;
            self.dirty = true;
        }
    }

    pub(super) fn semantic_scene(&self) -> SemanticScene {
        let focused_target = self.focus.as_ref().map(|key| {
            let window = window_summary(key, &self.windows[key]);
            SemanticFocus {
                fullscreen: self.windows[key].state["fullscreen"] == true,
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
        let Some(pointer_id) = pointer(source) else {
            return;
        };
        let ray = hit.and_then(|(target, xy, distance_m)| {
            let (target_kind, id) = if let Some(key) = self.target_surface(target) {
                (SemanticTargetKind::Surface, surface_id(&key))
            } else if let Target::Node(owner, node) = target {
                (SemanticTargetKind::Widget, semantic_widget_id(*owner, node))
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
                let position = Self::above_dock(eye, position, size, logical);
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

#[cfg(test)]
mod semantic_ids {
    use super::*;

    #[test]
    fn widget_ray_ids_fit_the_bridge_contract_and_preserve_identity() {
        let node = "controls:长标题/".repeat(20);
        let id = semantic_widget_id(u64::MAX, &node);
        assert!(xr_component_ipc::WidgetId::try_from(id.clone()).is_ok());
        assert_eq!(id, semantic_widget_id(u64::MAX, &node));
        assert_ne!(id, semantic_widget_id(1, &node));
        assert_ne!(semantic_widget_id(1, "a:b"), semantic_widget_id(1, "a.b"));
    }
}
