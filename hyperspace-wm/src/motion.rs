// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Result, ensure};
use hyperspace_scene::spatial::{add, cross, dot, scale, sub};
use std::time::Duration;

/// The centre eye and the great circle are fixed when the move is issued.
/// Radius changes independently, so a transfer never cuts through the user.
pub(super) struct WindowMotion {
    eye: [f32; 3],
    start_dir: [f32; 3],
    tangent: [f32; 3],
    angle: f32,
    radii: [f32; 2],
    destination: [f32; 3],
    elapsed: Duration,
    delay: Duration,
}

impl WindowMotion {
    pub(super) fn new(eye: [f32; 3], from: [f32; 3], to: [f32; 3]) -> Result<Self> {
        let a = sub(from, eye);
        let b = sub(to, eye);
        let radii = [dot(a, a).sqrt(), dot(b, b).sqrt()];
        ensure!(
            radii[0] > 0. && radii[1] >= 0.6,
            "window move requires a defined start direction and a target at least 0.6 m from the centre eye"
        );
        let start_dir = scale(a, radii[0].recip());
        let end_dir = scale(b, radii[1].recip());
        let axis = cross(start_dir, end_dir);
        let sin = dot(axis, axis).sqrt();
        let angle = sin.atan2(dot(start_dir, end_dir));
        let tangent = if sin > f32::EPSILON {
            scale(cross(axis, start_dir), sin.recip())
        } else {
            // Coincident or antipodal rays have no unique great-circle normal.
            let up = if start_dir[1].abs() < 0.9 {
                [0., 1., 0.]
            } else {
                [1., 0., 0.]
            };
            let t = cross(start_dir, up);
            scale(t, dot(t, t).sqrt().recip())
        };
        Ok(Self {
            eye,
            start_dir,
            tangent,
            angle,
            radii,
            destination: to,
            elapsed: Duration::ZERO,
            delay: Duration::ZERO,
        })
    }

    pub(super) fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub(super) fn advance(&mut self, dt: Duration) -> ([f32; 3], bool) {
        self.elapsed += dt;
        let elapsed = self.elapsed.saturating_sub(self.delay);
        if elapsed >= Duration::from_millis(320) {
            return (self.destination, true);
        }
        let t = 24. * elapsed.as_secs_f32();
        let progress = 1. - (1. + t) * (-t).exp();
        let (s, c) = (self.angle * progress).sin_cos();
        let dir = add(scale(self.start_dir, c), scale(self.tangent, s));
        let radius = self.radii[0] + (self.radii[1] - self.radii[0]) * progress;
        (add(self.eye, scale(dir, radius)), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn antipodal_move_keeps_radius_and_settles_at_the_commanded_pose() {
        let eye = [2., 1.6, 3.];
        let mut motion = WindowMotion::new(eye, [2., 1.6, 1.], [2., 1.6, 5.]).unwrap();
        let mut last = -2.;
        for _ in 0..27 {
            let (position, done) = motion.advance(Duration::from_millis(10));
            let dir = sub(position, eye);
            assert!(!done && (dot(dir, dir) - 4.).abs() < 1e-5 && dir[2] >= last);
            last = dir[2];
        }
        let (near, _) = motion.advance(Duration::from_millis(10));
        let error = sub(near, motion.destination);
        assert!(dot(error, error).sqrt() < 0.01 * 2. * std::f32::consts::PI);
        assert_eq!(
            motion.advance(Duration::from_millis(40)),
            ([2., 1.6, 5.], true)
        );
    }
}
