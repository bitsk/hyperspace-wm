// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use hyperspace_scene::spatial::{Frame, dot, horizon_spawn, sub, user_facing};
use xr_component_ipc::{
    ButtonTone, CognitivePlacement, CognitiveWidgetSurface, WidgetAction, WidgetAnchor, WidgetAtom,
    WidgetContainer, WidgetDelta, WidgetHand, WidgetId, WidgetMaterial, WidgetSize, WidgetValue,
};
use xr_spatial_kit::Widget;

const DISTANCE: f32 = 1.5;
const PIXELS_PER_METRE: f32 = 1000.;
const MAX_SURFACES: usize = 4;
pub(super) const POLICY: &str = "cognitive_anchor";
const GHOST_PREFIX: &str = "xr.ghost.";

pub(super) struct WidgetSurface {
    content: CognitiveWidgetSurface,
    root: String,
    target_window: Option<String>,
    expires: Instant,
    actions: BTreeMap<String, usize>,
}

impl WidgetSurface {
    /// Mirror an avatar-anchored task gauge into the companion's work ring.
    pub(super) fn aura_progress(&self) -> Option<f32> {
        if self.content.anchor != WidgetAnchor::AvatarAura { return None; }
        self.content.widgets.iter().find_map(|atom| {
            let WidgetAtom::MetricGauge { binding, min, max, .. } = atom else { return None };
            let WidgetValue::Number(value) = self.content.data_model.get(binding)? else { return None };
            (max > min).then(|| ((value - min) / (max - min)).clamp(0., 1.))
        })
    }

    pub(super) fn outline(&self) -> Value {
        let kinds: Vec<_> = self.content.widgets.iter().map(|widget| {
            // Use the protocol's tagged representation; omit text, bindings and values.
            json!(widget)["kind"].clone()
        }).collect();
        json!({"surface_id":self.content.surface_id,"container":self.content.container,"size":self.content.size_preset,"widgets":kinds})
    }


    fn size(&self) -> [f32; 2] {
        if self.content.container == WidgetContainer::RadialQuickRing {
            return [438., 360.];
        }
        match self.content.size_preset {
            WidgetSize::CompactPill => [250., 80.],
            WidgetSize::GlanceCard => [300., 160.],
            WidgetSize::ActionSheet => [360., 320.],
            WidgetSize::InspectorPanel => [400., 474.],
        }
    }

    fn row(&self, index: usize, logical: [f32; 2]) -> [f32; 4] {
        if self.content.container == WidgetContainer::RadialQuickRing {
            let angle = index as f32 * std::f32::consts::TAU / self.content.widgets.len() as f32;
            let (sin, cos) = angle.sin_cos();
            [
                logical[0] * 0.5 + 135. * sin - 55.,
                logical[1] * 0.5 - 124. * cos - 32.,
                110.,
                64.,
            ]
        } else {
            [14., 8. + 77. * index as f32, logical[0] - 28., 64.]
        }
    }

    fn slot(&self, name: &str, index: usize) -> String {
        format!("{}:{name}:{index}", self.root)
    }

    fn owns(&self, id: &str) -> bool {
        id == self.root
            || id
                .strip_prefix(&self.root)
                .is_some_and(|rest| rest.starts_with(':'))
    }

    fn atom_nodes(&self, index: usize) -> Vec<Widget> {
        use WidgetAtom::*;
        let logical = self.size();
        let rect = self.row(index, logical);
        let [x, y, w, h] = rect;
        let label_id = self.slot("label", index);
        let control_id = self.slot("control", index);
        let label = |text: &str, rect| Widget::text(&label_id, rect, text, "agent.text");
        let value = |binding: &WidgetId| &self.content.data_model[binding];
        let text = |binding| match value(binding) {
            WidgetValue::Text(text) => text.as_str(),
            _ => unreachable!("validated widget text binding"),
        };
        let number = |binding| match value(binding) {
            WidgetValue::Number(number) => *number,
            _ => unreachable!("validated widget number binding"),
        };
        let button = |text, action: &WidgetId, style| {
            Widget::button(&control_id, rect, text, action.as_str(), style)
        };
        match &self.content.widgets[index] {
            Label { text } => vec![label(text, rect)],
            StatusChip { binding } => vec![
                Widget::card(&self.slot("chip", index), rect, "panel.card"),
                label(text(binding), [x + 10., y, w - 20., h]),
            ],
            MetricGauge {
                label: title,
                binding,
                min,
                max,
            } => {
                let n = number(binding);
                let fill = w * ((n - min) / (max - min)).clamp(0., 1.);
                vec![
                    label(&format!("{title}  {n}"), [x, y, w, h - 14.]),
                    Widget::card(
                        &self.slot("track", index),
                        [x, y + h - 12., w, 8.],
                        "panel.card",
                    ),
                    Widget::card(
                        &self.slot("gauge", index),
                        [x, y + h - 12., fill, 8.],
                        "slider.primary",
                    ),
                ]
            }
            DiffPreview {
                label: title,
                before,
                after,
            } => vec![
                label(title, [x, y, w, 22.]),
                Widget::text(
                    &self.slot("remove", index),
                    [x, y + 22., w, 21.],
                    &format!("− {}", text(before)),
                    "text.primary",
                ),
                Widget::text(
                    &self.slot("add", index),
                    [x, y + 43., w, 21.],
                    &format!("+ {}", text(after)),
                    "text.primary",
                ),
            ],
            TimelineStep {
                label: title,
                binding,
            } => {
                let marker = match text(binding) {
                    "pending" => "○",
                    "active" => "◐",
                    "done" => "✓",
                    "failed" => "×",
                    _ => unreachable!("validated timeline status"),
                };
                vec![label(&format!("{marker}  {title}"), rect)]
            }
            SpatialButton {
                label,
                action,
                tone,
                ..
            } => {
                let style = match tone {
                    ButtonTone::Primary => "agent.primary",
                    ButtonTone::Secondary => "agent.secondary",
                    ButtonTone::Danger => "agent.danger",
                };
                let text = if *tone == ButtonTone::Danger {
                    format!("△  {label}")
                } else {
                    label.clone()
                };
                vec![button(&text, action, style)]
            }
            PrecisionSlider {
                label: title,
                binding,
                action,
                min,
                max,
                ..
            } => {
                let n = number(binding);
                let mut control = Widget::slider(
                    &control_id,
                    rect,
                    n,
                    *min,
                    *max,
                    action.as_str(),
                    "agent.slider",
                );
                control.text = format!("{title}  {n}");
                vec![control]
            }
            TogglePill {
                label,
                binding,
                action,
                ..
            } => {
                let active = matches!(value(binding), WidgetValue::Toggle(true));
                let state = if active { "开启" } else { "关闭" };
                vec![button(
                    &format!("{label}  {state}"),
                    action,
                    if active {
                        "agent.switch-on"
                    } else {
                        "agent.switch-off"
                    },
                )]
            }
            OptionCarousel {
                label,
                binding,
                action,
                ..
            } => vec![button(
                &format!("{label}  ‹ {} ›", text(binding)),
                action,
                "agent.secondary",
            )],
            MediaPreview {
                label: title,
                media,
            } => vec![
                Widget::icon(
                    &self.slot("cover", index),
                    [x, y + (h - 54.) * 0.5, 96., 54.],
                    media.id(),
                    "agent.cover",
                ),
                label(title, [x + 108., y, w - 108., h]),
            ],
            VoiceOrTextInput { .. } => {
                unreachable!("private input provider checked before rendering")
            }
        }
    }

    fn event(&self, node: &str, fraction: f32) -> Option<WidgetAction> {
        let atom = self.content.widgets.get(*self.actions.get(node)?)?;
        let model = &self.content.data_model;
        let (action, value) = match atom {
            WidgetAtom::SpatialButton { action, .. } => (action, None),
            WidgetAtom::PrecisionSlider {
                action,
                min,
                max,
                step,
                ..
            } => {
                let value = min + ((max - min) * fraction / step).round() * step;
                (action, Some(WidgetValue::Number(value.clamp(*min, *max))))
            }
            WidgetAtom::TogglePill {
                action, binding, ..
            } => (
                action,
                Some(WidgetValue::Toggle(matches!(
                    &model[binding],
                    WidgetValue::Toggle(false)
                ))),
            ),
            WidgetAtom::OptionCarousel {
                action,
                binding,
                options,
                ..
            } => {
                let WidgetValue::Text(current) = &model[binding] else {
                    unreachable!("validated carousel binding")
                };
                let index = options
                    .iter()
                    .position(|option| option == current)
                    .expect("declared selection");
                let next = if fraction < 0.5 {
                    (index + options.len() - 1) % options.len()
                } else {
                    (index + 1) % options.len()
                };
                (action, Some(WidgetValue::Text(options[next].clone())))
            }
            _ => return None,
        };
        Some(WidgetAction {
            surface_id: self.content.surface_id.clone(),
            action: action.clone(),
            value,
        })
    }
}

fn validate_widget_palette(theme: &Theme) -> Result<()> {
    use xr_component_ipc::contrast::apca;
        let lum = |rgb: [f32; 3]| {
            let weights = [0.212_672_9, 0.715_152_2, 0.072_175];
            rgb.into_iter()
                .zip(weights)
                .map(|(c, w)| f64::from(c).powf(2.4) * w)
                .sum::<f64>()
        };
        let [r, g, b, a] = theme.colour("text.primary");
        let text = lum([r, g, b]);
        let valid = a == 1.
            && [
                "agent.panel",
                "agent.primary",
                "agent.secondary",
                "agent.danger",
                "agent.slider",
            ]
            .into_iter()
            .all(|background| {
                let [r, g, b, a] = theme.colour(background);
                a == 1. && apca(text, lum([r, g, b])).abs() >= 75.
            });
    ensure!(valid, "native widget palette is below APCA 75");
    Ok(())
}

impl Desktop {
    /// Updated only by the presentation loop after locating the real hand joints.
    pub fn observe_cognitive_wrists(&mut self, wrists: [Option<[f32; 3]>; 2]) {
        self.cognitive_wrists = wrists.map(|position| position.map(|p| sub(p, self.ui_offset)));
    }

    /// The per-backend avatar frame retained for subsequent aura anchors.
    pub fn observe_cognitive_avatar(&mut self, presented: Option<xr_agent_avatar::Presentation>) {
        self.cognitive_avatar = presented.map(|mut pose| {
            pose.position = sub(pose.position, self.ui_offset);
            pose
        });
    }

    /// Retire the previous ray when the runtime's gaze action is not tracked.
    pub fn observe_cognitive_gaze(&mut self, gaze: Option<([f32; 3], [f32; 3])>) {
        use hyperspace_scene::spatial::{add, scale};
        self.cognitive_gaze = gaze.map(|(origin, direction)| {
            sub(add(origin, scale(direction, DISTANCE)), self.ui_offset)
        });
    }

    fn widget_frame(
        &self,
        surface: &WidgetSurface,
        local_frames: &BTreeMap<String, Frame>,
    ) -> Option<Frame> {
        let logical = surface.size();
        let size = logical.map(|px| px / PIXELS_PER_METRE);
        let (eye, orientation) = self.horizon_head?;
        let half_fov = self.cognitive_fov()? * 0.5;
        let half_angle = |size: f32, distance: f32| (size * 0.5 / distance).atan().to_degrees();
        let width = half_angle(size[0], DISTANCE);
        let height = half_angle(size[1], DISTANCE);
        let angles = |point| {
            let forward = sub(horizon_spawn(eye, orientation, 0., 0., 1.), eye);
            let right = [-forward[2], 0., forward[0]];
            let v = sub(point, eye);
            let x = dot(v, right);
            let z = dot(v, forward);
            [
                (-x).atan2(z).to_degrees(),
                v[1].atan2(x.hypot(z)).to_degrees(),
            ]
        };
        let visible = |yaw: f32, pitch: f32| {
            yaw.abs() + width + 1. <= half_fov
                && yaw.abs() <= 35.
                && pitch - height >= -25.
                && pitch + height <= 10.
        };
        let occupied = |point: [f32; 3], size: [f32; 2]| {
            let [x, y] = angles(point);
            let v = sub(point, eye);
            let distance = dot(v, v).sqrt();
            (
                x,
                y,
                half_angle(size[0], distance),
                half_angle(size[1], distance),
            )
        };
        let clear = |yaw: f32, pitch: f32| {
            let overlaps = |(x, y, w, h): (f32, f32, f32, f32)| {
                (yaw - x).abs() < w + width + 3. && (pitch - y).abs() < h + height + 3.
            };
            self.windows
                .values()
                .filter(|w| self.visible_window(w))
                .all(|w| !overlaps(occupied(w.position, w.size)))
                && local_frames
                    .iter()
                    .chain(self.peers.values().flat_map(|p| p.spawn_frames.iter()))
                    .filter(|(id, _)| !surface.owns(id))
                    .all(|(_, frame)| !overlaps(occupied(frame.position, frame.size)))
        };
        let anchor = match &surface.content.anchor {
            WidgetAnchor::WorldOrbit => None,
            WidgetAnchor::WindowEdge { .. } => {
                let target = surface.target_window.as_ref()?;
                let window = self
                    .windows
                    .get(target)
                    .filter(|window| self.visible_window(window))?;
                Some((window.position, window.size))
            }
            WidgetAnchor::HandWrist { hand } => {
                let hand = usize::from(*hand == WidgetHand::Right);
                Some((self.cognitive_wrists[hand]?, [0.16, 0.16]))
            }
            WidgetAnchor::GazeToast => Some((self.cognitive_gaze?, [0.12, 0.12])),
            WidgetAnchor::AvatarAura => {
                let avatar = self.cognitive_avatar?;
                Some((avatar.position, [avatar.radius_m * 2.; 2]))
            }
        };
        let candidates = if let Some((position, footprint)) = anchor {
            let v = sub(position, eye);
            let distance = dot(v, v).sqrt();
            let [yaw, pitch] = angles(position);
            let object_width = half_angle(footprint[0], distance);
            let object_height = half_angle(footprint[1], distance);
            let side = object_width + width + 3.01;
            let up = object_height + height + 3.01;
            [
                (yaw - side, pitch),
                (yaw + side, pitch),
                (yaw, pitch + up),
                (yaw, pitch - up),
            ]
        } else {
            let edge = (half_fov - width - 1.).min(35.);
            let upper = 8. - height;
            let lower = -23. + height;
            [(-edge, upper), (edge, upper), (-edge, lower), (edge, lower)]
        };
        let (yaw, pitch) = candidates
            .into_iter()
            .find(|&(yaw, pitch)| visible(yaw, pitch) && clear(yaw, pitch))?;
        let point = horizon_spawn(eye, orientation, yaw, pitch, DISTANCE);
        Some(Frame::new(point, size, logical, user_facing(point, eye)))
    }

    pub(super) fn upsert_cognitive_surface(
        &mut self,
        peer: &mut Peer,
        content: CognitiveWidgetSurface,
    ) -> Result<()> {
        content.validate().map_err(anyhow::Error::msg)?;
        validate_widget_palette(&self.shell_theme)?;
        ensure!(
            !content.surface_id.as_str().starts_with(GHOST_PREFIX)
                && content.container != WidgetContainer::GhostVolume,
            "layout previews require CognitiveGhost"
        );
        ensure!(
            peer.widget_surfaces.len() < MAX_SURFACES,
            "limit_exceeded: cognitive surface slots are full"
        );
        ensure!(
            !peer.widget_surfaces.contains_key(&content.surface_id),
            "surface already declared; use a data delta"
        );
        for atom in &content.widgets {
            match atom {
                WidgetAtom::MediaPreview { media, .. } => {
                    ensure!(
                        media.cover_path().is_file(),
                        "official Aether cover is not installed"
                    );
                }
                WidgetAtom::VoiceOrTextInput { .. } => {
                    bail!("voice or text input requires a private input-provider binding")
                }
                _ => {}
            }
        }
        let target_window = match &content.anchor {
            WidgetAnchor::WindowEdge { target } => Some(
                self.windows
                    .iter()
                    .find_map(|(key, w)| {
                        (self.visible_window(w) && cognitive::surface_id(key) == target.as_str())
                            .then(|| key.clone())
                    })
                    .context("unknown_surface: attached window is unavailable")?,
            ),
            _ => None,
        };
        let root = format!("agent-widget:{}", content.surface_id.as_str());
        let ttl = content.ttl_ms.unwrap_or(match content.container {
            WidgetContainer::SpatialToast => 3_000,
            WidgetContainer::GhostVolume => 6_000,
            _ => 30_000,
        });
        let mut surface = WidgetSurface {
            content,
            root,
            target_window,
            expires: Instant::now() + Duration::from_millis(ttl.into()),
            actions: BTreeMap::new(),
        };
        let frame = self.widget_frame(&surface, &peer.spawn_frames).context(
            "anchor provider unavailable or no unobstructed widget slot in current view",
        )?;
        let logical = surface.size();
        let position = frame.position;
        let root = Widget::spatial_group(&surface.root, logical, frame.size, position)
            .with_spatial_policy(POLICY);
        let background = Widget::card(
            &surface.slot("background", 0),
            [0., 0., logical[0], logical[1]],
            "agent.panel",
        )
        .parent(&surface.root);
        let mut nodes = vec![root, background];
        for (index, atom) in surface.content.widgets.iter().enumerate() {
            if let Some(minimum) = atom.minimum_hit_angle() {
                let rect = surface.row(index, logical);
                let angle = (rect[2].min(rect[3]) / PIXELS_PER_METRE * 0.5 / DISTANCE)
                    .atan()
                    .to_degrees()
                    * 2.;
                ensure!(
                    angle >= minimum,
                    "widget preset cannot satisfy the requested hit angle"
                );
                surface
                    .actions
                    .insert(surface.slot("control", index), index);
            }
            nodes.extend(
                surface
                    .atom_nodes(index)
                    .into_iter()
                    .map(|w| w.parent(&surface.root)),
            );
        }
        let nodes = nodes
            .into_iter()
            .map(|w| serde_json::from_value::<Node>(w.upsert()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        peer.nodes
            .extend(nodes.into_iter().map(|n| (n.node_id.clone(), n)));
        peer.spawn_frames.insert(surface.root.clone(), frame);
        peer.widget_surfaces
            .insert(surface.content.surface_id.clone(), surface);
        self.changed();
        Ok(())
    }

    pub(super) fn show_cognitive_ghost(
        &mut self,
        peer: &mut Peer,
        placements: Vec<CognitivePlacement>,
    ) -> Result<()> {
        ensure!(
            (1..=3).contains(&placements.len()),
            "layout preview requires one to three slots"
        );
        let (eye, orientation) = self
            .horizon_head
            .context("valid head pose required for preview")?;
        let [left, right] = self.view_bounds.context("display FOV is unavailable")?;
        let mut seen = BTreeSet::new();
        let mut intervals = Vec::new();
        let mut prepared = Vec::new();
        for (index, placement) in placements.into_iter().enumerate() {
            let pose = placement.pose;
            let half = placement.width_deg * 0.5;
            ensure!(
                seen.insert(placement.target.clone())
                    && (-35. ..=35.).contains(&pose.yaw_deg)
                    && (-25. ..=10.).contains(&pose.pitch_deg)
                    && (0.6..=10.).contains(&pose.distance_m)
                    && (2.2..=60.).contains(&placement.width_deg)
                    && pose.yaw_deg - half >= left - 0.001
                    && pose.yaw_deg + half <= right + 0.001,
                "preview slot violates display bounds or repeats a window"
            );
            let window = self
                .windows
                .iter()
                .find_map(|(key, window)| {
                    (cognitive::surface_id(key) == placement.target
                        && self.visible_window(window)
                        && window.has_window_controls()
                        && window.state["parent_surface_id"].is_null())
                    .then_some(window)
                })
                .context("unknown_surface: visible toplevel required for preview")?;
            if !placement.visible {
                ensure!(
                    self.orbit.is_some() && index != 0,
                    "only narrow-view previews can hide slots"
                );
                continue;
            }
            intervals.push([pose.yaw_deg - half, pose.yaw_deg + half]);
            let logical = Self::logical(window);
            let width = 2. * pose.distance_m * half.to_radians().tan();
            let size = [width, width * logical[1] / logical[0]];
            let point = horizon_spawn(
                eye,
                orientation,
                -pose.yaw_deg,
                pose.pitch_deg,
                pose.distance_m,
            );
            let frame = Frame::new(point, size, logical, user_facing(point, eye));
            let surface_id =
                WidgetId::try_from(format!("{GHOST_PREFIX}{index}")).map_err(anyhow::Error::msg)?;
            let root_id = format!("agent-widget:{}", surface_id.as_str());
            let root =
                Widget::spatial_group(&root_id, logical, size, point).with_spatial_policy(POLICY);
            let background = Widget::card(
                &format!("{root_id}:outline"),
                [0., 0., logical[0], logical[1]],
                "agent.ghost",
            )
            .parent(&root_id);
            let nodes = [root, background]
                .into_iter()
                .map(|w| serde_json::from_value::<Node>(w.upsert()))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let surface = WidgetSurface {
                content: CognitiveWidgetSurface {
                    surface_id,
                    material: WidgetMaterial::GhostWireframe,
                    size_preset: WidgetSize::ActionSheet,
                    container: WidgetContainer::GhostVolume,
                    anchor: WidgetAnchor::WorldOrbit,
                    ttl_ms: None,
                    widgets: Vec::new(),
                    data_model: BTreeMap::new(),
                },
                root: root_id,
                target_window: None,
                expires: Instant::now() + Duration::from_secs(6),
                actions: BTreeMap::new(),
            };
            prepared.push((surface, frame, nodes));
        }
        intervals.sort_by(|a, b| a[0].total_cmp(&b[0]));
        ensure!(
            !prepared.is_empty() && intervals.windows(2).all(|p| p[1][0] - p[0][1] >= 2.999),
            "preview slots overlap"
        );
        self.clear_cognitive_ghosts(peer);
        for (surface, frame, nodes) in prepared {
            peer.nodes
                .extend(nodes.into_iter().map(|node| (node.node_id.clone(), node)));
            peer.spawn_frames.insert(surface.root.clone(), frame);
            peer.widget_surfaces
                .insert(surface.content.surface_id.clone(), surface);
        }
        self.changed();
        Ok(())
    }

    pub(super) fn clear_cognitive_ghosts(&mut self, peer: &mut Peer) {
        peer.widget_surfaces.retain(|_, surface| {
            if surface.content.container != WidgetContainer::GhostVolume {
                return true;
            }
            peer.nodes.retain(|id, _| !surface.owns(id));
            peer.spawn_frames.remove(&surface.root);
            self.changed();
            false
        });
    }

    pub(super) fn patch_cognitive_surface(
        &mut self,
        peer: &mut Peer,
        delta: WidgetDelta,
    ) -> Result<()> {
        delta.validate().map_err(anyhow::Error::msg)?;
        let scene = peer
            .widget_surfaces
            .get_mut(&delta.surface_id)
            .context("surface is not owned by this connection")?;
        scene
            .content
            .apply_delta(delta)
            .map_err(anyhow::Error::msg)?;
        for index in 0..scene.content.widgets.len() {
            for atom in scene.atom_nodes(index) {
                let old = peer.nodes.get_mut(&atom.id).expect("declared atom node");
                if old.text != atom.text
                    || old.value != atom.value
                    || old.rect != atom.rect
                    || old.style_id != atom.style_id
                {
                    old.text = atom.text;
                    old.value = atom.value;
                    old.rect = atom.rect;
                    old.style_id = atom.style_id;
                    self.changed();
                }
            }
        }
        Ok(())
    }

    pub(super) fn refresh_cognitive_surfaces(&mut self, peer: &mut Peer, now: Instant) {
        peer.widget_surfaces.retain(|_, surface| {
            if surface.expires <= now
                || surface
                    .target_window
                    .as_ref()
                    .is_some_and(|window| !self.windows.contains_key(window))
            {
                let owns = |id: u64, node: &str| id == peer.id && surface.owns(node);
                self.cancel_if(
                    |target| matches!(target, Target::Node(id, node) if owns(*id, node)),
                    "cognitive widget expired",
                );
                self.hovers.retain(|_, (id, node)| !owns(*id, node));
                self.lifts.retain(|(id, node), _| !owns(*id, node));
                peer.nodes.retain(|id, _| !surface.owns(id));
                peer.spawn_frames.remove(&surface.root);
                self.changed();
                return false;
            }
            if surface.content.anchor != WidgetAnchor::WorldOrbit {
                let frame = self.widget_frame(surface, &peer.spawn_frames);
                let prior = match frame {
                    Some(frame) => peer.spawn_frames.insert(surface.root.clone(), frame),
                    None => peer.spawn_frames.remove(&surface.root),
                };
                if frame.is_some() != prior.is_some() {
                    if frame.is_none() {
                        self.cancel_if(
                            |target| matches!(target, Target::Node(id, node) if *id == peer.id && surface.owns(node)),
                            "cognitive anchor unavailable",
                        );
                    }
                    self.changed();
                } else if frame != prior {
                    self.placement_changed = true;
                }
            }
            true
        });
    }

    pub(super) fn emit_cognitive_action(
        &mut self,
        id: u64,
        node: &str,
        phase: &str,
        local: [f32; 2],
        source: &str,
    ) -> Result<()> {
        if phase != "release" || source == "debug" || !self.captures.contains_key(source) {
            return Ok(());
        }
        let peer = &self.peers[&id];
        let target = &peer.nodes[node];
        let [_, _, width, height] = target.rect;
        if !(0. ..=width).contains(&local[0]) || !(0. ..=height).contains(&local[1]) {
            return Ok(());
        }
        if let Some(action) = peer
            .widget_surfaces
            .values()
            .find_map(|scene| scene.event(node, local[0] / width))
        {
            peer.send_event(
                &self.session,
                "CognitiveWidgetAction",
                serde_json::to_value(action)?,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod palette_tests {
    use super::*;

    #[test]
    fn dark_and_light_widget_text_meets_contrast_for_extreme_tints() {
        for dark in [true, false] {
            for tint in [[0., 0., 0., 1.], [1., 1., 1., 1.], [1., 0., 0., 1.]] {
                let theme = Theme::from_aether(tint, tint, dark);
                validate_widget_palette(&theme).unwrap();
                assert!(theme.colour("protected.panel")[3] >= 0.92);
            }
        }
    }
}
