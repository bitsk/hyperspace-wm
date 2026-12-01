use hyperspace_scene::spatial::{Frame, add, scale, sub};
#[test]
fn tilted_world_ray_round_trips_to_panel_pixels() {
    let mut frame = Frame::new(
        [0.42, 1.26, -1.84],
        [1.2, 0.7],
        [3840., 2160.],
        [-11.5, 31., 7.],
    );
    for radius in [0., 1.72] {
        frame.curve = radius;
        let centre = frame.point([1920., 1080.], 0.);
        for i in 0..3 {
            assert!((centre[i] - frame.position[i]).abs() < 1e-6);
        }
        let eye = add(frame.position, scale(frame.normal(), 1.4));
        for xy in [[16., 13.], [1920., 1080.], [3750., 2033.]] {
            let point = frame.point(xy, 0.);
            let (hit, t) = frame.project(eye, sub(point, eye)).unwrap();
            assert!((hit[0] - xy[0]).hypot(hit[1] - xy[1]) < 0.5);
            assert!((t - 1.).abs() < 1e-5);
        }
    }
}
