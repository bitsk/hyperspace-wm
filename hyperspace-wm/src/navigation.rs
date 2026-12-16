// SPDX-License-Identifier: GPL-3.0-or-later
//! Back is resolved against the last committed scene, never the last telemetry update.
use super::*;
use xr_component_ipc::{PanelLayer, PanelRoute};

#[derive(Default)]
pub(super) struct Navigation {
    order: Vec<Entry>,
    pub esc_down: bool,
    pub host_keyboard_pointer: bool,
    pub surface_active: bool,
    pub vertical_fov: Option<f32>,
}

struct Entry {
    owner: u64,
    root: String,
    route: PanelRoute,
    returns: Vec<Option<String>>,
    selected: Option<String>,
}

pub(super) fn root_of<'a>(nodes: &'a BTreeMap<String, Node>, id: &str) -> Option<&'a Node> {
    let mut n = nodes.get(id)?;
    while n.parent_id != "root" {
        n = nodes.get(&n.parent_id)?;
    }
    Some(n)
}

impl Navigation {
    pub(super) fn keyboard_visible(&self) -> bool {
        self.order
            .iter()
            .any(|entry| entry.route.layer == PanelLayer::Keyboard)
    }

    pub fn remove(&mut self, owner: u64) {
        self.order.retain(|entry| entry.owner != owner);
    }

    pub fn validate(peer: &Peer, nodes: &BTreeMap<String, Node>) -> Result<()> {
        let mut names = BTreeSet::new();
        let mut quick = false;
        for node in nodes.values() {
            let Some(route) = &node.navigation else {
                continue;
            };
            let name = Desktop::panel_command(node).context("navigation requires managed root")?;
            ensure!(
                node.kind == "Group" && node_id(name) && names.insert(name),
                "ambiguous managed root"
            );
            ensure!(
                route.path.len() <= 8 && route.path.iter().all(|step| node_id(step)),
                "invalid navigation path"
            );
            ensure!(
                matches!(peer.role, Some(Role::ShellChrome | Role::SpatialApplet)),
                "wrong_role"
            );
            if route.layer == PanelLayer::Quick {
                ensure!(
                    !quick && peer.role == Some(Role::ShellChrome),
                    "duplicate or unauthorized quick panel"
                );
                quick = true;
            }
            if route.layer == PanelLayer::Keyboard {
                ensure!(
                    name == "keyboard"
                        && peer.endpoint == "system_ui"
                        && peer.role == Some(Role::ShellChrome),
                    "wrong keyboard owner"
                );
            }
            if let Some(old) = peer.nodes.get(&node.node_id) {
                ensure!(
                    old.navigation
                        .as_ref()
                        .is_some_and(|n| n.layer == route.layer)
                        && old.action_id == node.action_id
                        && old.logical_size == node.logical_size
                        && old.size_m == node.size_m,
                    "managed frame changed during navigation"
                );
            }
        }
        Ok(())
    }

    pub fn changed_root(peer: &Peer, nodes: &BTreeMap<String, Node>, id: &str) -> bool {
        let Some(old) = root_of(&peer.nodes, id) else {
            return false;
        };
        let Some(new) = root_of(nodes, id) else {
            return true;
        };
        old.node_id != new.node_id || old.navigation != new.navigation
    }
}

/// Fit the same logical surface to the binocular reading area. A user's subsequent
/// drag/scale is retained because this runs only on the first visible frame.
pub(super) fn fit(
    node: &Node,
    pitch: f32,
    distance: f32,
    limits: [Option<f32>; 2],
) -> (f32, f32, [f32; 2]) {
    let [Some(horizontal), vertical] = limits else {
        return (node.yaw_deg, pitch, node.size_m);
    };
    let Some(route) = &node.navigation else {
        return (node.yaw_deg, pitch, node.size_m);
    };
    if horizontal >= 60. && vertical.is_none_or(|v| v >= 50.) {
        return (node.yaw_deg, pitch, node.size_m);
    }
    // Reserve a lower band for text input even before the keyboard opens.
    // Opening it must not move the page or cover the field under the pointer.
    let (tilt, height) = match (route.layer, vertical) {
        (PanelLayer::Quick | PanelLayer::Task, Some(v)) => (0.17 * v, Some(0.56 * v)),
        (PanelLayer::Keyboard, Some(v)) => (-0.30 * v, Some(0.30 * v)),
        (PanelLayer::Keyboard, None) => (pitch, None),
        (PanelLayer::Notice, Some(v)) => (0.34 * v, Some(0.22 * v)),
        (PanelLayer::Notice, None) => (pitch, None),
        _ => (0., vertical.map(|v| v * 0.90)),
    };
    let extent = |span: f32| 2. * distance * (span.to_radians() * 0.5).tan();
    let mut factor = (extent(horizontal * 0.90) / node.size_m[0]).min(1.);
    if let Some(span) = height {
        factor = factor.min(extent(span) / node.size_m[1]);
    }
    let size = node.size_m.map(|s| s * factor);
    (0., tilt, size)
}

impl Desktop {
    pub fn set_panel_field(&mut self, fov: [f32; 2]) -> Result<()> {
        ensure!(
            fov.into_iter().all(|v| v > 0. && v < 180.),
            "invalid panel field"
        );
        self.navigation.vertical_fov = Some(fov[1]);
        self.observe_view_bounds([-fov[0] * 0.5, fov[0] * 0.5])
    }

    pub(super) fn panel_field(&self) -> [Option<f32>; 2] {
        [self.cognitive_fov(), self.navigation.vertical_fov]
    }

    pub(super) fn commit_navigation(&mut self, p: &Peer, nodes: &BTreeMap<String, Node>) {
        let had_keyboard = self.navigation.keyboard_visible();
        self.navigation.order.retain(|e| {
            e.owner != p.id || nodes.get(&e.root).is_some_and(|n| n.navigation.is_some())
        });
        if had_keyboard && !self.navigation.keyboard_visible() {
            self.applet_input = None;
        }
        self.hovers
            .retain(|_, (id, node)| *id != p.id || !Navigation::changed_root(p, nodes, node));
        for n in nodes.values() {
            let Some(route) = &n.navigation else { continue };
            if let Some(entry) = self
                .navigation
                .order
                .iter_mut()
                .find(|e| e.owner == p.id && e.root == n.node_id)
            {
                if entry.route == *route {
                    continue;
                }
                let old_depth = entry.route.path.len() + usize::from(entry.route.modal);
                let depth = route.path.len() + usize::from(route.modal);
                if depth > old_depth && route.path.starts_with(&entry.route.path) {
                    entry.returns.push(entry.selected.take());
                    entry.returns.resize(depth, None);
                } else if depth < old_depth && entry.route.path.starts_with(&route.path) {
                    entry.returns.truncate(depth + 1);
                    entry.selected = entry.returns.pop().flatten().filter(|id| {
                        nodes
                            .get(id)
                            .is_some_and(|node| node.enabled && node.visible)
                            && root_of(nodes, id).is_some_and(|root| root.node_id == n.node_id)
                    });
                    if let Some(id) = &entry.selected {
                        self.hovers.insert("navigation".into(), (p.id, id.clone()));
                    }
                } else {
                    entry.returns.clear();
                    entry.returns.resize(depth, None);
                    entry.selected = None;
                }
                entry.route = route.clone();
                continue;
            }
            // A quick surface replaces the previous quick surface, never an ordinary task.
            if route.layer == PanelLayer::Quick {
                for other in &self.navigation.order {
                    if other.route.layer == PanelLayer::Quick && other.owner != p.id {
                        if let Some(peer) = self.peers.get(&other.owner) {
                            if let Err(err) =
                                Self::send_navigation(&self.session, peer, other, "hide")
                            {
                                eprintln!("dismiss quick panel: {err}");
                            }
                        }
                    }
                }
            }
            if route.layer != PanelLayer::Notice {
                self.navigation.surface_active = false;
            }
            self.navigation.order.push(Entry {
                owner: p.id,
                root: n.node_id.clone(),
                route: route.clone(),
                selected: None,
                returns: vec![None; route.path.len() + usize::from(route.modal)],
            });
        }
    }

    fn send_navigation(session: &str, peer: &Peer, entry: &Entry, intent: &str) -> Result<()> {
        let panel = peer
            .nodes
            .get(&entry.root)
            .and_then(Self::panel_command)
            .context("panel no longer present")?;
        Peer::deliver_ui(peer.send(
            session,
            "ComponentCommand",
            "0",
            json!({
                "endpoint":peer.endpoint,"panel":panel,"intent":intent,"route":entry.route
            }),
        ))
        .map(|_| ())
    }

    pub(super) fn select_navigation(&mut self, target: Option<&Target>) -> Result<bool> {
        self.dirty |= self.hovers.remove("navigation").is_some();
        let panel = match target {
            Some(Target::Node(owner, node)) => self
                .peers
                .get(owner)
                .and_then(|p| root_of(&p.nodes, node))
                .map(|root| (*owner, root.node_id.as_str())),
            Some(t) => t.companion_key().and_then(Self::panel_key),
            None => None,
        };
        let order = &mut self.navigation.order;
        if let Some(entry) = order
            .iter()
            .rev()
            .find(|e| e.route.layer == PanelLayer::Popover)
        {
            if panel != Some((entry.owner, entry.root.as_str())) {
                let peer = self
                    .peers
                    .get(&entry.owner)
                    .context("popover owner unavailable")?;
                Self::send_navigation(&self.session, peer, entry, "hide")?;
                return Ok(true);
            }
        }
        if let Some(i) = order
            .iter()
            .position(|e| panel == Some((e.owner, e.root.as_str())))
        {
            let mut entry = order.remove(i);
            if entry.route.layer != PanelLayer::Notice {
                self.navigation.surface_active = false;
            }
            if let Some(Target::Node(_, node)) = target {
                entry.selected = Some(node.clone());
            }
            order.push(entry);
        }
        Ok(false)
    }

    pub(super) fn select_running_task(&mut self, app_id: &str) -> bool {
        let endpoint = app_id.strip_suffix(".desktop").unwrap_or(app_id);
        let order = &mut self.navigation.order;
        let Some(i) = order.iter().rposition(|entry| {
            entry.route.layer == PanelLayer::Task
                && self.peers.get(&entry.owner).is_some_and(|peer| {
                    peer.role == Some(Role::SpatialApplet) && peer.endpoint == endpoint
                })
        }) else {
            return false;
        };
        let entry = order.remove(i);
        self.navigation.surface_active = false;
        order.push(entry);
        self.changed();
        true
    }

    fn navigate_back(&mut self) -> Result<bool> {
        let Some(entry) = self
            .navigation
            .order
            .iter()
            .filter(|e| {
                e.route.layer != PanelLayer::Notice
                    && !(self.navigation.surface_active && e.route.layer == PanelLayer::Task)
                    && self
                        .peers
                        .get(&e.owner)
                        .is_some_and(|p| !self.immersive_controls || p.endpoint == "system_ui")
            })
            .max_by_key(|e| match e.route.layer {
                PanelLayer::Popover => 4,
                PanelLayer::Keyboard => 3,
                PanelLayer::Quick => 2,
                _ => 1,
            })
        else {
            return Ok(false);
        };
        let intent = if entry.route.modal || !entry.route.path.is_empty() {
            "back"
        } else {
            "hide"
        };
        Self::send_navigation(&self.session, &self.peers[&entry.owner], entry, intent)?;
        if entry.route.layer == PanelLayer::Keyboard && intent == "hide" {
            self.applet_input = None;
        }
        if self.immersive_controls && intent == "hide" && entry.route.layer == PanelLayer::Quick {
            self.immersive_controls = false;
            self.changed();
        }
        Ok(true)
    }

    pub fn controller_back(&mut self) -> Result<()> {
        ensure!(self.focused, "XR session not focused");
        if self.physical_approval_pending() {
            return Ok(());
        }
        let captured = !self.captures.is_empty();
        self.cancel("controller back");
        if captured {
            return Ok(());
        }
        if self.opaque_session.is_some() && !self.immersive_controls {
            self.toggle_immersive_menu()?;
            return Ok(());
        }
        if self.navigate_back()? {
            return Ok(());
        }
        if self.toggle_immersive_menu()? {
            return Ok(());
        }
        if self.focus.is_some() && self.focus_applied {
            self.surface_input(json!({"kind":"key","keycode":1,"pressed":true}))?;
            self.surface_input(json!({"kind":"key","keycode":1,"pressed":false}))?;
        }
        Ok(())
    }
}
