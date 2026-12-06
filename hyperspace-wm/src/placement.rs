// SPDX-License-Identifier: GPL-3.0-or-later
use hyperspace_scene::spatial::{Frame, add, dot, scale, sub, user_facing};

/// Conservative box enclosing the curved sheet and its companion controls.
/// The curved sheet bends towards the eye on both edges.
struct Envelope {
    center: [f32; 3],
    half_axes: [[f32; 3]; 3],
    normal: [f32; 3],
    yaw: f32,
    half_angle: f32,
    radius: f32,
}

impl Envelope {
    fn new(eye: [f32; 3], frame: Frame) -> Self {
        let normal = frame.normal();
        let lip = if frame.curve > 0. {
            frame.curve * (1. - (frame.size[0] / (2. * frame.curve)).cos())
        } else {
            0.
        };
        let unit = frame.size[0] / frame.logical[0].max(1.);
        let footer = 52. * unit;
        let center = add(
            frame.position,
            add(scale(frame.down, footer / 2.), scale(normal, lip / 2.)),
        );
        let half_axes = [
            scale(frame.right, frame.size[0] / 2. + 16. * unit),
            scale(frame.down, (frame.size[1] + footer) / 2. + 8. * unit),
            scale(normal, lip / 2. + 0.025),
        ];
        let ray = sub(center, eye);
        let yaw = ray[0].atan2(-ray[2]);
        let mut half_angle = 0_f32;
        for x in [-1., 1.] {
            for y in [-1., 1.] {
                for z in [-1., 1.] {
                    let p = add(
                        ray,
                        add(
                            scale(half_axes[0], x),
                            add(scale(half_axes[1], y), scale(half_axes[2], z)),
                        ),
                    );
                    half_angle = half_angle.max(angle_between(p[0].atan2(-p[2]), yaw));
                }
            }
        }
        let v = sub(frame.position, eye);
        Self {
            center,
            half_axes,
            normal,
            yaw,
            half_angle,
            radius: dot(v, v).sqrt(),
        }
    }

    fn separated(&self, other: &Self) -> bool {
        if angle_between(self.yaw, other.yaw)
            >= self.half_angle + other.half_angle + 3_f32.to_radians()
        {
            return true;
        }
        // A foreground placement must have clearance across the entire box,
        // including its oblique far edge. A single separating axis is sufficient.
        (self.radius - other.radius).abs() > 0.10
            && [self.normal, other.normal].into_iter().any(|axis| {
                let extent: f32 = self
                    .half_axes
                    .iter()
                    .chain(&other.half_axes)
                    .map(|&v| dot(v, axis).abs())
                    .sum();
                dot(sub(self.center, other.center), axis).abs() > extent + 0.015
            })
    }
}

fn angle_between(a: f32, b: f32) -> f32 {
    (a - b).sin().atan2((a - b).cos()).abs()
}

pub(super) fn place(eye: [f32; 3], requested: Frame, occupied: &[Frame]) -> [f32; 3] {
    if occupied.is_empty() {
        return requested.position;
    }
    let others: Vec<_> = occupied.iter().map(|&f| Envelope::new(eye, f)).collect();
    let fits = |position| {
        let mut frame = Frame::new(
            position,
            requested.size,
            requested.logical,
            user_facing(position, eye),
        );
        frame.curve = requested.curve;
        // Preserve the actual orientation when evaluating an unmodified request.
        let frame = if position == requested.position { requested } else { frame };
        let envelope = Envelope::new(eye, frame);
        others.iter().all(|other| envelope.separated(other))
    };
    if fits(requested.position) {
        return requested.position;
    }
    let mut v = sub(requested.position, eye);
    if dot(v, v) < 1e-6 {
        v = [0., 0., -0.6];
    }
    let radius = dot(v, v).sqrt();
    if others.iter().any(|o| radius + 0.10 < o.radius) {
        // Pulling forward prefers the first safe layer along the requested ray.
        let mut r = radius - 0.05;
        while r >= 0.6 {
            let p = add(eye, scale(v, r / radius));
            if fits(p) {
                return p;
            }
            r -= 0.05;
        }
    }
    let mut layer = 1.;
    loop {
        for step in 0..=180 {
            let (s, c) = (step as f32).to_radians().sin_cos();
            for sign in [1., -1.] {
                let ray = [v[0] * c - sign * v[2] * s, v[1], v[2] * c + sign * v[0] * s];
                let p = add(eye, scale(ray, layer));
                if fits(p) {
                    return p;
                }
            }
        }
        // Large windows can fill the entire ring. An outer ring clears it.
        layer += 0.5 / radius;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oblique_drag_and_resize_clear_the_whole_box() {
        let eye = [0., 1.6, 0.];
        let window = |p, w| Frame::new(p, [w, 0.8], [1280., 800.], user_facing(p, eye));
        let other = window([0., 1.6, -1.8], 1.5);
        for (position, width) in [
            ([0.6, 1.6, -1.7], 1.5),
            ([1., 1.6, -1.55], 2.4),
            ([0.42, 1.6, -1.59], 1.9),
        ] {
            let mut requested = window(position, width);
            requested.curve = width / (std::f32::consts::PI / 6.);
            let safe = place(eye, requested, &[other]);
            let mut moved = window(safe, width);
            moved.curve = requested.curve;
            assert!(Envelope::new(eye, moved).separated(&Envelope::new(eye, other)));
            if position[2] == -1.59 {
                assert!(
                    dot(sub(safe, eye), sub(safe, eye))
                        <= dot(sub(position, eye), sub(position, eye))
                );
            }
        }
    }
}
