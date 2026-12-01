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

#[test]
fn companion_peer_commands_switch_skin_and_reclaim_task_halo_on_disconnect() {
    use hyperspace_wm::desktop::Desktop;
    use serde_json::{Value, json};
    use std::{sync::mpsc, thread, time::Duration};
    use xr_agent_avatar::{Eye, Model, Presentation};
    use xr_component_ipc::Client;
    use xr_protocols::Role;
    use xr_spatial_kit::{Scene, taskbar};

    let dir = std::env::temp_dir().join(format!("xr-companion-{}", std::process::id()));
    let socket = dir.join("shell.sock");
    let (observations, desktop_observations) = mpsc::channel();
    let worker_socket = socket.clone();
    let (ready, can_connect) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut desktop = Desktop::new(&worker_socket, false).unwrap();
        let angle = std::f32::consts::FRAC_PI_4;
        let eyes = [-0.03, 0.03].map(|x| Eye {
            position: [x, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            fov: [-angle, angle, angle, -angle],
        });
        ready.send(()).unwrap();
        loop {
            desktop.tick().unwrap();
            match desktop_observations.recv_timeout(Duration::from_millis(1)) {
                Ok(report) => {
                    let report: mpsc::Sender<Option<Presentation>> = report;
                    report.send(desktop.agent_companion(eyes).0).unwrap();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    can_connect.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut dock = Client::connect(
        &socket,
        "dock",
        Role::ShellChrome,
        &["core.v1", "scene.v1", "companion.v1"],
    )
    .unwrap();
    let mut agent = Client::connect(
        &socket,
        "test-companion",
        Role::CognitiveAgent,
        &["core.v1", "companion.v1"],
    )
    .unwrap();
    let request = |client: &mut Client, kind, payload: Value, reply| {
        let id = client.send(kind, payload, &[]).unwrap();
        for _ in 0..16 {
            let packet = client.recv(500).unwrap().expect("companion reply");
            if packet.message["request_id"] == id {
                assert_eq!(packet.message["type"], reply);
                return;
            }
        }
        panic!("WM did not reply to {kind}");
    };
    let pose = || {
        let (report, got_pose) = mpsc::channel();
        observations.send(report).unwrap();
        got_pose
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap()
    };
    let scene = Scene::new(
        taskbar::CENTER_LOGICAL,
        taskbar::CENTER_SIZE,
        taskbar::CENTER_POSITION,
        taskbar::POLICY,
    )
    .with_rotation(taskbar::ROTATION);
    request(
        &mut dock,
        "SceneTransaction",
        json!({
            "base_revision": "0", "revision": "1", "operations": scene.operations()
        }),
        "SceneApplied",
    );
    assert_eq!(pose().model, Model::Crystal);
    request(
        &mut dock,
        "CompanionSkin",
        json!({"skin": "porcelain_spirit"}),
        "CompanionApplied",
    );
    request(
        &mut agent,
        "CompanionPresence",
        json!({
            "state": "working", "progress_percent": 65
        }),
        "CompanionApplied",
    );
    let working = pose();
    assert_eq!(working.model, Model::Porcelain);
    assert_eq!(working.halo_progress, Some(0.65));

    request(
        &mut dock,
        "CompanionSkin",
        json!({"skin": "light_only"}),
        "CompanionApplied",
    );
    assert_eq!(pose().model, Model::Dot);
    assert_eq!(pose().halo_progress, None);
    drop(agent);
    request(
        &mut dock,
        "CompanionSkin",
        json!({"skin": "origami_sky_bird"}),
        "CompanionApplied",
    );
    let recovered = pose();
    assert_eq!(recovered.model, Model::Bird);
    assert_eq!(recovered.halo_progress, None);

    drop(dock);
    drop(observations);
    worker.join().unwrap();
    std::fs::remove_dir(dir).unwrap();
}
