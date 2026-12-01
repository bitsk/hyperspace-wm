// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use hyperspace_scene::spatial::{Frame, horizon_spawn, user_facing};

/// The cockpit is world-locked at the first valid view. Its active window
/// remains a normal window for grabbing, resizing and client input.
pub(super) struct Orbit {
    bounds: [f32; 2],
    wide: BTreeMap<String, (PreviousPlacement, [f32; 2])>,
    eye: [f32; 3],
    orientation: [f32; 4],
    pub(super) active: Option<String>,
    pub(super) hints: Option<[Frame; 2]>,
}

impl Orbit {
    pub(super) fn remove_window(&mut self, key: &str) {
        self.wide.remove(key);
        if self.active.as_deref() == Some(key) {
            self.active = None;
        }
    }

    fn position(&self, yaw: f32) -> [f32; 3] {
        horizon_spawn(self.eye, self.orientation, -yaw, 0., 1.8)
    }

    fn width(angle: f32) -> f32 {
        3.6 * (angle.to_radians() * 0.5).tan()
    }

    fn new(bounds: [f32; 2], eye: [f32; 3], orientation: [f32; 4]) -> Self {
        let mut orbit = Self {
            bounds,
            wide: BTreeMap::new(),
            eye,
            orientation,
            active: None,
            hints: None,
        };
        if bounds[1] - bounds[0] >= 44. {
            orbit.hints = Some([bounds[0] + 1.25, bounds[1] - 1.25].map(|yaw| {
                let position = orbit.position(yaw);
                Frame::new(
                    position,
                    [Self::width(2.5), 0.42],
                    [16., 84.],
                    user_facing(position, eye),
                )
            }));
        }
        orbit
    }
}

impl Desktop {
    pub(super) fn leave_orbit(&mut self) {
        if let Some(orbit) = self.orbit.take() {
            for (key, (old, size)) in orbit.wide {
                if let Some(w) = self.windows.get_mut(&key) {
                    w.position = old.position;
                    w.rotation = old.rotation;
                    w.size = size;
                    if let Some(motion) = old.motion {
                        self.moves.insert(key, motion);
                    } else {
                        self.moves.remove(&key);
                    }
                }
            }
            self.changed();
        }
    }

    /// Horizontal limits of the binocular field in centre-eye coordinates.
    pub fn observe_view_bounds(&mut self, bounds: [f32; 2]) -> Result<()> {
        let span = bounds[1] - bounds[0];
        ensure!(
            span > 0. && span < 180.,
            "invalid binocular horizontal field {bounds:?}"
        );
        if self.view_bounds.is_none_or(|[left, right]| {
            (left - bounds[0]).abs().max((right - bounds[1]).abs()) > 0.05
        }) {
            self.view_bounds = Some(bounds);
            self.semantic_dirty = true;
        }
        if span >= 60. {
            self.leave_orbit();
        } else if let Some((eye, q)) = self.horizon_head {
            // Head tracking changes eye orientations every frame. Ignore
            // sub-pixel floating-point variation in the relative calibration.
            if self.orbit.as_ref().is_none_or(|o| {
                (o.bounds[0] - bounds[0])
                    .abs()
                    .max((o.bounds[1] - bounds[1]).abs())
                    > 0.001
                    || o.hints.is_some() != (span >= 44.)
            }) {
                self.leave_orbit();
                self.orbit = Some(Orbit::new(bounds, eye, q));
                self.changed();
            }
            self.sync_orbit()?;
        }
        Ok(())
    }

    fn orbit_member(&self, w: &Window) -> bool {
        self.visible_window(w) && w.has_window_controls() && w.state["parent_surface_id"].is_null()
    }

    pub(super) fn orbit_neighbour(&self, forward: bool) -> Option<&str> {
        let active = self.orbit.as_ref()?.active.as_deref()?;
        let mut members = self
            .windows
            .iter()
            .filter(|(k, w)| k.as_str() != active && self.orbit_member(w))
            .map(|(k, _)| k.as_str());
        if forward {
            members
                .clone()
                .find(|k| *k > active)
                .or_else(|| members.next())
        } else {
            members
                .clone()
                .rev()
                .find(|k| *k < active)
                .or_else(|| members.next_back())
        }
    }

    pub(super) fn rotate_orbit(&mut self, forward: bool) -> Result<()> {
        let next = self
            .orbit_neighbour(forward)
            .context("no other window in orbit")?
            .to_owned();
        self.set_focus(Some(next))?;
        self.sync_orbit()?;
        let orbit = self.orbit.as_ref().expect("active orbit");
        let key = orbit.active.as_ref().expect("focused orbit member");
        let position = orbit.position(orbit.bounds[usize::from(forward)]);
        let target = orbit.position((orbit.bounds[0] + orbit.bounds[1]) * 0.5);
        let motion = crate::motion::WindowMotion::new(orbit.eye, position, target)?;
        self.windows
            .get_mut(key)
            .expect("active orbit member")
            .position = position;
        self.moves.insert(key.to_owned(), motion);
        Ok(())
    }

    fn sync_orbit(&mut self) -> Result<()> {
        let Some(orbit) = self.orbit.as_ref() else {
            return Ok(());
        };
        let active = orbit.active.as_deref();
        let usable = |k: &&str| self.windows.get(*k).is_some_and(|w| self.orbit_member(w));
        let selected = self
            .focus
            .as_deref()
            .filter(usable)
            .or_else(|| active.filter(usable))
            .or_else(|| {
                self.windows
                    .iter()
                    .find(|(_, w)| self.orbit_member(w))
                    .map(|(k, _)| k.as_str())
            });
        if active == selected {
            return Ok(());
        }
        let selected = selected.map(str::to_owned);
        let orbit = self.orbit.as_mut().expect("orbit selected above");
        if let Some(key) = selected.as_deref() {
            let span = orbit.bounds[1] - orbit.bounds[0];
            let angle = if orbit.hints.is_some() {
                (span * 0.8).min(span - 11.)
            } else {
                span * 0.8
            };
            let target = orbit.position((orbit.bounds[0] + orbit.bounds[1]) * 0.5);
            let w = self.windows.get_mut(key).expect("live orbit member");
            let motion = crate::motion::WindowMotion::new(orbit.eye, w.position, target)?;
            orbit.wide.entry(key.to_owned()).or_insert_with(|| {
                (
                    PreviousPlacement {
                        position: w.position,
                        rotation: w.rotation,
                        placed: true,
                        motion: self.moves.remove(key),
                    },
                    w.size,
                )
            });
            let width = Orbit::width(angle);
            w.size = [width, width * w.size[1] / w.size[0]];
            self.moves.insert(key.to_owned(), motion);
        }
        orbit.active = selected;
        self.changed();
        Ok(())
    }
}
