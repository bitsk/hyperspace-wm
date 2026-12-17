// SPDX-License-Identifier: GPL-3.0-or-later
//! Regressions for observed taskbar anchoring and hover stalls. No XR pose injection.
use super::*;
use hyperspace_scene::spatial::{add, dot, scale, sub};
use xr_spatial_kit::{Scene, Widget, taskbar};

fn peer(d: &Desktop, id: u64, scene: Scene) -> Peer {
    Peer {
        socket: Some(SeqPacket::connect(&d.path).unwrap()),
        id,
        generation: "1".into(),
        endpoint: if id == 1 { "dock" } else { "system_ui" }.into(),
        role: Some(Role::ShellChrome),
        capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
        revision: 1,
        widget_surfaces: BTreeMap::new(),
        spawn_frames: BTreeMap::new(),
        nodes: scene
            .widgets
            .iter()
            .map(|w| {
                let n: Node = serde_json::from_value(w.upsert()).unwrap();
                (n.node_id.clone(), n)
            })
            .collect(),
        root: Root {
            logical: scene.logical_size,
            size: scene.size_m,
            position: scene.position_m,
            policy: scene.policy,
            rotation: scene.rotation_degrees,
        },
        used_buffers: UsedSnapshotIds::default(),
    }
}
fn close(a: [f32; 3], b: [f32; 3]) {
    assert!(
        sub(a, b).iter().all(|d| d.abs() < 0.00001),
        "{a:?} != {b:?}"
    );
}
#[test]
fn hover_reuses_other_rasters_without_freezing_text_or_window_updates() {
    let dir = std::env::temp_dir().join(format!(
        "xr-hover-regression-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), true).unwrap();
    let mut scene = Scene::new([320., 100.], [0.32, 0.1], [0., 1.6, -1.7], "world_locked");
    scene.push(Widget::card("bg", [0., 0., 320., 100.], "panel.background"));
    for (id, x) in [("a", 10.), ("b", 160.)] {
        scene.push(Widget::button(
            id,
            [x, 20., 140., 60.],
            id,
            "ui:test",
            "button.secondary",
        ));
    }
    d.peers.insert(1, peer(&d, 1, scene));
    d.windows.insert(
        "test:1".into(),
        Window {
            owner: 1,
            state: json!({"role":"toplevel","workspace":0}),
            width: 32,
            height: 32,
            pixels: Arc::new(PanelPixels::owned(vec![255; 32 * 32 * 4])),
            position: [0., 1.5, -1.5],
            rotation: [0.; 3],
            placed: true,
            size: [0.32, 0.32],
            frame: 1,
            last_submission: 1,
            opaque: false,
            minimized: false,
            curved: false,
        },
    );
    assert!(
        d.panels(xr_shell_raster::rasterize, false)
            .unwrap()
            .unwrap()
            .1
    );
    let window = d.windows.get_mut("test:1").unwrap();
    let mut protocol = window.state.clone();
    protocol["commit_serial"] = json!("2");
    assert!(!window.update_protocol_state(protocol.clone()));
    assert_eq!(window.state["commit_serial"], "2");
    protocol["title"] = json!("renamed");
    assert!(window.update_protocol_state(protocol));
    let next_pixels = Arc::new(PanelPixels::owned(vec![37; 32 * 32 * 4]));
    d.windows.get_mut("test:1").unwrap().pixels = next_pixels.clone();
    d.refresh_window_panel("test:1", false);
    let (updated, layout_changed) = d
        .panels(xr_shell_raster::rasterize, false)
        .unwrap()
        .unwrap();
    assert!(!layout_changed);
    assert!(Arc::ptr_eq(
        &updated
            .iter()
            .find(|p| p.id == "window:test:1")
            .unwrap()
            .bgra,
        &next_pixels
    ));
    assert!(
        d.panels(xr_shell_raster::rasterize, false)
            .unwrap()
            .is_none()
    );
    d.refresh_window_panel("test:1", true);
    assert!(
        d.panels(xr_shell_raster::rasterize, false)
            .unwrap()
            .unwrap()
            .1
    );
    let rasters = |d: &mut Desktop| -> BTreeMap<String, Arc<PanelPixels>> {
        d.dirty = true;
        d.panels(xr_shell_raster::rasterize, false)
            .unwrap()
            .unwrap()
            .0
            .iter()
            .cloned()
            .map(|p| {
                assert_eq!(p.bgra.read().len(), (p.width * p.height * 4) as usize);
                (p.id, p.bgra)
            })
            .collect()
    };
    let normal = rasters(&mut d);
    assert!(Arc::ptr_eq(
        &normal["window:test:1"],
        &d.windows["test:1"].pixels
    ));
    d.hovers.insert("regression".into(), (1, "a".into()));
    let hover = rasters(&mut d);
    for (id, pixels) in &normal {
        assert!(Arc::ptr_eq(pixels, &hover[id]), "hover repainted {id}");
    }
    assert_eq!(normal["node:1:a"].read()[..], hover["node:1:a"].read()[..]);
    d.hovers.clear();
    let restored = rasters(&mut d);
    assert!(Arc::ptr_eq(&normal["node:1:a"], &restored["node:1:a"]));
    d.captures.insert(
        "regression".into(),
        Capture {
            button: 272,
            button_sent: false,
            click: None,
            target: Target::Node(1, "a".into()),
            surface: None,
            resize_frame: None,
            resize_rotation: [0.; 3],
            size: [0.; 2],
            logical: [0.; 2],
            id: "1".into(),
            interaction: "1".into(),
            grab: None,
            start: [0.; 2],
            position: [0.; 3],
        },
    );
    let pressed = rasters(&mut d);
    assert!(Arc::ptr_eq(&pressed["node:1:a"], &normal["node:1:a"]));
    assert!(Arc::ptr_eq(&pressed["node:1:b"], &normal["node:1:b"]));
    d.captures.clear();
    d.peers
        .get_mut(&1)
        .unwrap()
        .nodes
        .get_mut("b")
        .unwrap()
        .text = "updated".into();
    d.windows.get_mut("test:1").unwrap().frame += 1;
    d.windows.get_mut("test:1").unwrap().pixels =
        Arc::new(PanelPixels::owned(vec![128; 32 * 32 * 4]));
    let updated = rasters(&mut d);
    assert!(!Arc::ptr_eq(&updated["node:1:b"], &normal["node:1:b"]));
    assert!(!Arc::ptr_eq(
        &updated["window:test:1"],
        &normal["window:test:1"]
    ));
    assert!(Arc::ptr_eq(&updated["node:1:a"], &normal["node:1:a"]));
    assert!(Arc::ptr_eq(&updated["node:1:bg"], &normal["node:1:bg"]));
    // The audited adjacent-button case: slop from the earlier draw must
    // not steal a real face hit or a nearer slop edge from the next button.
    d.windows.clear();
    for (id, x) in [("a", 10.), ("b", 32.)] {
        d.peers.get_mut(&1).unwrap().nodes.get_mut(id).unwrap().rect = [x, 20., 20., 20.];
    }
    d.horizon_head = Some(([0., 1.6, 0.], [0., 0., 0., 1.]));
    for x in [42., 31.8] {
        let origin = [(x - 160.) * 0.001, 1.6 - (30. - 50.) * 0.001, 0.];
        assert_eq!(
            d.pointer_target("audit", origin, [0., 0., -1.]).as_deref(),
            Some("node:1:b")
        );
    }
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn islands_share_motion_capture_and_scene_refresh_without_moving_world_panels() {
    let dir = std::env::temp_dir().join(format!(
        "xr-taskbar-regression-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), true).unwrap();
    let mut dock = Scene::new(
        taskbar::CENTER_LOGICAL,
        taskbar::CENTER_SIZE,
        taskbar::CENTER_POSITION,
        taskbar::POLICY,
    )
    .with_rotation(taskbar::ROTATION);
    dock.push(Widget::card(
        "center",
        [0., 0., 620., 72.],
        "dock.background",
    ));
    dock.push(
        Widget::spatial_group(
            "left",
            taskbar::SIDE_LOGICAL,
            taskbar::SIDE_SIZE,
            taskbar::LEFT_POSITION,
        )
        .with_rotation(taskbar::ROTATION)
        .with_spatial_policy(taskbar::POLICY),
    );
    dock.push(Widget::card("left-bg", [0., 0., 340., 72.], "dock.background").parent("left"));
    let mut system = Scene::new([600., 700.], [0.6, 0.7], [1.18, 1.6, -1.74], "world_locked")
        .with_rotation([0., -18., 0.]);
    system.push(
        Widget::spatial_group(
            "right",
            taskbar::SIDE_LOGICAL,
            taskbar::SIDE_SIZE,
            taskbar::RIGHT_POSITION,
        )
        .with_rotation(taskbar::ROTATION)
        .with_spatial_policy(taskbar::POLICY),
    );
    system.push(Widget::card("right-bg", [0., 0., 340., 72.], "dock.background").parent("right"));
    system.push(
        Widget::button(
            "status",
            [26., 10., 52., 52.],
            "",
            "ui:control",
            "dock.status-icon",
        )
        .parent("right-bg"),
    );
    system.push(Widget::card(
        "control",
        [0., 0., 600., 700.],
        "panel.background",
    ));
    d.peers.insert(1, peer(&d, 1, dock));
    d.peers.insert(2, peer(&d, 2, system));
    let frame = |d: &Desktop, id, name: &str| {
        let p = &d.peers[&id];
        d.node_frame(p, &p.nodes[name]).unwrap()
    };
    let world = frame(&d, 2, "control");
    d.update_head([0., 1.6, 0.], [0., 0., 0., 1.], 1. / 72.);
    assert_eq!(d.taskbar_follow.mode(), "fixed");
    let fixed_center = frame(&d, 1, "center");
    d.update_head([0.3, 1.7, 0.2], [0., 0.3826834, 0., 0.9238795], 1.);
    close(frame(&d, 1, "center").position, fixed_center.position);
    d.taskbar_follow.set_mode(true);
    let yaw = 45f32.to_radians();
    let q = [0., (yaw / 2.).sin(), 0., (yaw / 2.).cos()];
    for _ in 0..120 {
        d.update_head([0.3, 1.7, 0.2], q, 1. / 72.);
    }
    let center = frame(&d, 1, "center");
    let left = frame(&d, 1, "left-bg");
    let right = frame(&d, 2, "right-bg");
    let eye = [0.3, 1.7, 0.2];
    for island in [left, center, right] {
        let to_eye = sub(eye, island.position);
        assert!((to_eye[1] - 0.62).abs() < 0.00001);
        assert!((to_eye[0].hypot(to_eye[2]) - 2.2).abs() < 0.00001);
        let cross = hyperspace_scene::spatial::cross(to_eye, island.normal());
        assert!(dot(cross, cross) < 0.00000001);
        let top = island.point([island.logical[0] / 2., 0.], 0.);
        let bottom = island.point([island.logical[0] / 2., island.logical[1]], 0.);
        assert!(dot(sub(bottom, top), to_eye).abs() < 0.00001);
        assert!(bottom[1] < top[1]);
        assert!(dot(sub(bottom, top), [to_eye[0], 0., to_eye[2]]) > 0.);
    }
    assert!(
        sub(center.position, taskbar::CENTER_POSITION)
            .iter()
            .any(|d| d.abs() > 0.2)
    );
    assert!(center.right[2].abs() > 0.5);
    let horizontal_normal = [-center.right[2], 0., center.right[0]];
    for (island, design) in [
        (left, taskbar::LEFT_POSITION),
        (right, taskbar::RIGHT_POSITION),
    ] {
        close(
            sub(island.position, center.position),
            add(
                scale(center.right, design[0]),
                scale(horizontal_normal, design[2] - taskbar::CENTER_POSITION[2]),
            ),
        );
        assert!((design[0].hypot(design[2]) - taskbar::RADIUS_M).abs() < 0.00001);
        assert_eq!(island.curve, taskbar::RADIUS_M);
        assert!((island.normal()[1] - center.normal()[1]).abs() < 0.00001);
        // Curved face pixels must round-trip through the same ray intersection.
        for xy in [[8., 36.], [170., 36.], [332., 36.]] {
            let point = island.point(xy, 0.);
            let normal = island.normal_at(xy);
            let (hit, _) = island
                .project(add(point, scale(normal, 0.3)), scale(normal, -1.))
                .unwrap();
            assert!((hit[0] - xy[0]).abs() < 0.001 && (hit[1] - xy[1]).abs() < 0.001);
        }
    }
    let arc_gap = taskbar::RADIUS_M * taskbar::RIGHT_POSITION[0].atan2(-taskbar::RIGHT_POSITION[2])
        - taskbar::CENTER_SIZE[0] * 0.5
        - taskbar::SIDE_SIZE[0] * 0.5;
    assert!((arc_gap - taskbar::GAP_PX * taskbar::SCALE_M).abs() < 0.00001);
    assert!(dot(left.normal(), center.normal()) < 0.99);
    assert!(dot(right.normal(), center.normal()) < 0.99);
    close(frame(&d, 2, "control").position, world.position);
    close(frame(&d, 2, "control").normal(), world.normal());
    // The same resolved frame drives rendering and ray projection after motion.
    let button = frame(&d, 2, "status");
    let (xy, _) = button
        .project(
            add(button.position, scale(button.normal(), 0.3)),
            scale(button.normal(), -1.),
        )
        .unwrap();
    assert!((xy[0] - 26.).abs() < 0.001 && (xy[1] - 26.).abs() < 0.001);
    assert!(dot(button.normal(), right.normal_at([52., 36.])) > 0.9999);
    let to_button = sub(button.position, eye);
    let direction = scale(to_button, dot(to_button, to_button).sqrt().recip());
    assert_eq!(
        d.pointer_target("regression", eye, direction).as_deref(),
        Some("node:2:status")
    );
    d.captures.insert(
        "regression".into(),
        Capture {
            button: 272,
            button_sent: false,
            click: None,
            target: Target::Node(2, "status".into()),
            surface: None,
            resize_frame: None,
            resize_rotation: [0.; 3],
            size: [0.; 2],
            logical: [0.; 2],
            id: "1".into(),
            interaction: "1".into(),
            grab: None,
            start: [0.; 2],
            position: [0.; 3],
        },
    );
    assert!(!d.update_head([1., 1.8, 1.], [0., 0., 0., 1.], 1.));
    close(frame(&d, 1, "center").position, center.position);
    close(frame(&d, 1, "left-bg").position, left.position);
    close(frame(&d, 2, "right-bg").position, right.position);
    d.captures.clear();
    // Periodic system-state transactions or a reconnect do not restart the anchor.
    let node = d.peers[&2].nodes["right"].clone();
    d.peers
        .get_mut(&2)
        .unwrap()
        .nodes
        .insert("right".into(), node);
    close(frame(&d, 2, "right-bg").position, right.position);
    d.update_head([0.5, 1.7, 0.4], q, 1. / 72.);
    assert_ne!(frame(&d, 1, "center").position, center.position);
    close(
        sub(
            frame(&d, 2, "right-bg").position,
            frame(&d, 1, "center").position,
        ),
        add(
            scale(center.right, taskbar::RIGHT_POSITION[0]),
            scale(
                horizontal_normal,
                taskbar::RIGHT_POSITION[2] - taskbar::CENTER_POSITION[2],
            ),
        ),
    );
    let current = frame(&d, 1, "center");
    d.taskbar_follow.set_mode(false);
    d.update_head([1., 2., 1.], [0., 0., 0., 1.], 1.);
    close(frame(&d, 1, "center").position, current.position);
    close(frame(&d, 1, "center").normal(), current.normal());
    d.taskbar_follow.set_mode(true);
    close(frame(&d, 1, "center").position, current.position);
    close(frame(&d, 1, "center").normal(), current.normal());
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

fn interaction_desktop() -> Desktop {
    let dir = std::env::temp_dir().join(format!(
        "xr-input-regression-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), true).unwrap();
    d.ui_anchor_ready = true;
    d.focused = true;
    d.horizon_head = Some(([0., 1.5, 0.], [0., 0., 0., 1.]));
    d.active_peer = Some((
        9,
        "surface_provider".into(),
        Value::Null,
        vec!["focus.v1".into(), "window.v1".into()],
    ));
    for (key, x, id) in [("test:1", 0., "1"), ("test:2", 1.2, "2")] {
        d.windows.insert(key.into(),Window {owner:9,state:json!({"role":"toplevel","workspace":0,"width":800,"height":600,"surface_id":id,"window_server_generation":"test"}),width:800,height:600,pixels:Arc::new(PanelPixels::owned(vec![255;800*600*4])),position:[x,1.5,-1.5],rotation:[0.;3],placed:true,size:[0.8,0.6],frame:1,last_submission:1,opaque:false,minimized:false,curved:false});
    }
    d.focus = Some("test:1".into());
    d.focus_applied = true;
    d
}
fn inputs(d: &Desktop) -> Vec<Value> {
    d.outbox
        .borrow()
        .iter()
        .filter(|(_, kind, _)| kind == "SurfaceInput")
        .map(|(_, _, p)| p.clone())
        .collect()
}
fn attach_dialog(d: &mut Desktop) {
    let mut dialog = d.windows["test:1"].clone();
    dialog.state = json!({"role":"toplevel","workspace":0,"surface_id":"3",
        "window_server_generation":"test","parent_surface_id":"1",
        "width":400,"height":300,"mapped":true});
    d.windows.insert("test:3".into(), dialog);
}

#[test]
fn dialog_follows_its_owner_and_returns_focus_through_the_seat() {
    let mut d = interaction_desktop();
    attach_dialog(&mut d);
    assert!(!d.dialog_of_focus("test:3"));
    d.navigation.surface_active = true;
    assert!(d.dialog_of_focus("test:3"));
    assert!(!d.windows["test:3"].has_window_controls());
    for curved in [false, true] {
        let root = d.windows.get_mut("test:1").unwrap();
        root.position[0] += 0.125;
        root.curved = curved;
        let parent = d.window_frame("test:1", 0).unwrap();
        let child = d.window_frame("test:3", 0).unwrap();
        close(child.position, parent.point([400., 300.], 0.004));
        assert_eq!(child.curve > 0., curved);
        assert_eq!(child.logical, [400., 300.]);
    }
    d.set_focus(Some("test:3".into())).unwrap();
    d.controller_back().unwrap();
    assert!(inputs(&d).is_empty());
    d.acknowledge_focus(d.focus_epoch, Some("3"), true).unwrap();
    d.controller_back().unwrap();
    let events = inputs(&d);
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|e| e["surface_id"] == "3" && e["keycode"] == 1)
    );
    d.remove_window("test:3").unwrap();
    assert_eq!(d.focus.as_deref(), Some("test:1"));
    assert!(!d.focus_applied);
    d.acknowledge_focus(d.focus_epoch, Some("1"), true).unwrap();
    assert!(d.focus_applied);
    attach_dialog(&mut d);
    d.set_focus(Some("test:3".into())).unwrap();
    d.navigation.surface_active = false;
    d.remove_window("test:3").unwrap();
    assert!(!d.navigation.surface_active);
}

#[test]
fn x11_transients_fit_but_nested_popups_keep_their_offset() {
    let mut d = interaction_desktop();
    attach_dialog(&mut d);
    let w = d.windows.get_mut("test:3").unwrap();
    w.state["role"] = json!("xwayland");
    w.state["x11_override_redirect"] = json!(false);
    w.state["popup_x"] = json!(-90);
    w.state["popup_y"] = json!(880);
    w.state["width"] = json!(1600);
    let root = d.window_frame("test:1", 0).unwrap();
    let child = d.window_frame("test:3", 0).unwrap();
    close(child.position, root.point([400., 525.], 0.004));
    assert_eq!(child.logical, [1600., 300.]);
    assert_eq!(child.size, [0.8, 0.15]);
    let mut popup = d.windows["test:3"].clone();
    popup.state = json!({"role":"popup","surface_id":"4","window_server_generation":"test",
        "parent_surface_id":"3","popup_x":-60,"popup_y":10,"width":80,"height":40});
    d.windows.insert("test:4".into(), popup);
    close(
        d.window_frame("test:4", 0).unwrap().position,
        child.point([-20., 30.], 0.004),
    );
    assert!(d.visible_window(&d.windows["test:4"]));
    d.windows.get_mut("test:1").unwrap().minimized = true;
    assert!(!d.visible_window(&d.windows["test:4"]));
    d.windows.get_mut("test:1").unwrap().minimized = false;
    for parent in ["missing", "4"] {
        d.windows.get_mut("test:3").unwrap().state["parent_surface_id"] = json!(parent);
        assert!(!d.visible_window(&d.windows["test:4"]));
        assert!(d.window_frame("test:4", 0).is_none());
    }
}

#[test]
fn last_hover_after_back_does_not_terminate_the_desktop() {
    let mut d = interaction_desktop();
    let mut scene = Scene::new([640., 360.], [0.64, 0.36], [0., 1.5, -1.7], "world_locked");
    scene.push(
        Widget::horizon_panel("capsule", [640., 360.], [0.64, 0.36], 0., 0., 1.7).managed(
            "zhiwei",
            xr_component_ipc::PanelRoute::new(xr_component_ipc::PanelLayer::Task, &[], false),
        ),
    );
    scene.push(
        Widget::button("entry", [0., 0., 520., 60.], "", "entry", "dock.pill").parent("capsule"),
    );
    let mut applet = peer(&d, 4, scene);
    applet.endpoint = "xr-zhiwei".into();
    applet.role = Some(Role::SpatialApplet);
    let client = d.listener.accept().unwrap().unwrap();
    d.commit_navigation(&applet, &applet.nodes);
    d.peers.insert(4, applet);
    d.controller_back().unwrap();
    // The applet exits between two input samples, before the next IPC poll.
    drop(client);
    d.emit_node(4, "entry", "hover", [10., 10.], "virtual:right")
        .unwrap();
    d.tick().unwrap();
    assert!(!d.peers.contains_key(&4));
    assert_eq!(d.focus.as_deref(), Some("test:1"));
    assert!(inputs(&d).is_empty());
    d.controller_back().unwrap();
    assert_eq!(inputs(&d).len(), 2);
}

#[test]
fn popup_removal_reconciles_only_its_focused_ancestor() {
    let mut d = interaction_desktop();
    let mut popup = d.windows["test:1"].clone();
    popup.state = json!({"role":"popup","surface_id":"3","parent_surface_id":"1","window_server_generation":"test"});
    d.windows.insert("test:3".into(), popup.clone());
    let epoch = d.focus_epoch;
    d.remove_window("test:3").unwrap();
    assert_eq!(d.focus.as_deref(), Some("test:1"));
    assert!(d.focus_applied);
    assert_eq!(d.focus_epoch, epoch);
    assert!(
        d.outbox
            .borrow()
            .iter()
            .any(|(_, kind, p)| kind == "FocusChanged" && p["surface_id"] == "1")
    );
    d.focus = Some("test:2".into());
    d.focus_applied = true;
    d.outbox.borrow_mut().clear();
    d.windows.insert("test:3".into(), popup);
    d.remove_window("test:3").unwrap();
    assert_eq!(d.focus_epoch, epoch);
    assert!(d.focus_applied);
    assert!(d.outbox.borrow().is_empty());
}
#[test]
fn surface_buttons_pending_focus_cancel_and_double_click_coordinates() {
    let mut d = interaction_desktop();
    let source = "debug_ray:left";
    let hit = |xy| Some((Target::Window("test:1".into()), xy));
    for button in [272, 273, 274] {
        d.outbox.borrow_mut().clear();
        d.pointer_button(hit([110., 120.]), "press", source, button)
            .unwrap();
        d.cancel_pointer(source, "tracking lost");
        let events = inputs(&d);
        let buttons: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "pointer_button")
            .map(|e| {
                (
                    e["button"].as_u64().unwrap(),
                    e["pressed"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(buttons, vec![(button as u64, true), (button as u64, false)]);
    }
    // A pending right press retains its identity after asynchronous FocusApplied.
    d.focus_applied = false;
    d.pointer_button(hit([130., 140.]), "press", source, 273)
        .unwrap();
    d.outbox.borrow_mut().clear();
    d.focus_applied = true;
    d.flush_pending_surface_input().unwrap();
    assert!(
        inputs(&d)
            .iter()
            .any(|p| p["button"] == 273 && p["pressed"] == true)
    );
    d.cancel_pointer(source, "cancel");
    // Release before focus ack must produce neither delayed press nor orphan release.
    d.focus_applied = false;
    d.pointer_button(hit([150., 160.]), "press", source, 274)
        .unwrap();
    d.pointer_button(hit([150., 160.]), "release", source, 274)
        .unwrap();
    d.outbox.borrow_mut().clear();
    d.focus_applied = true;
    d.flush_pending_surface_input().unwrap();
    assert!(inputs(&d).is_empty());
    d.pointer_button(hit([200., 220.]), "press", source, 272)
        .unwrap();
    d.pointer_button(hit([201., 220.]), "release", source, 272)
        .unwrap();
    d.last_clicks.get_mut(source).unwrap().at = Instant::now() - Duration::from_millis(220);
    d.outbox.borrow_mut().clear();
    d.pointer_button(hit([214., 220.]), "press", source, 272)
        .unwrap();
    d.pointer_button(hit([216., 221.]), "release", source, 272)
        .unwrap();
    let motions: Vec<_> = inputs(&d)
        .into_iter()
        .filter(|p| p["kind"] == "pointer_motion")
        .collect();
    assert_eq!(motions.len(), 2);
    assert!(motions.iter().all(|p| p["x"] == 200. && p["y"] == 220.));
    // A drag must not seed a stabilized click, and cancellation clears history.
    d.pointer_button(hit([300., 220.]), "press", source, 272)
        .unwrap();
    d.pointer_button(hit([370., 220.]), "drag", source, 272)
        .unwrap();
    d.pointer_button(hit([370., 220.]), "release", source, 272)
        .unwrap();
    assert!(!d.last_clicks.contains_key(source));
    d.pointer_button(hit([200., 220.]), "press", source, 272)
        .unwrap();
    d.pointer_button(hit([200., 220.]), "release", source, 272)
        .unwrap();
    d.set_xr_focus(false);
    assert!(d.last_clicks.is_empty());
}
#[test]
fn squeeze_moves_and_scales_without_client_click_and_hover_scroll_owns_target() {
    let mut d = interaction_desktop();
    let ray = [0., 0., -1.];
    let origin = [-0.12, 1.5, 0.];
    let initial = d.windows["test:1"].position;
    let size = d.windows["test:1"].size;
    assert!(matches!(d.scroll_target(origin, ray), Some(ScrollTarget::Surface(key)) if key == "test:1"));
    assert!(d.scroll_target([3., 1.5, 0.], ray).is_none());
    d.ray_squeeze(origin, ray, "press", "debug_ray:left")
        .unwrap();
    assert!(matches!(
        d.captures["debug_ray:left"].target,
        Target::Move(_)
    ));
    d.ray_squeeze([0.12, 1.5, 0.], ray, "press", "debug_ray:right")
        .unwrap();
    assert!(d.bimanual.contains_key("test:1"));
    assert!(d.scroll_target([1.2, 1.5, 0.], ray).is_none());
    d.ray_squeeze([0.25, 1.5, 0.], ray, "drag", "debug_ray:right")
        .unwrap();
    assert!(d.windows["test:1"].size[0] > size[0]);
    assert!(inputs(&d).is_empty());
    d.cancel("back");
    assert_eq!(d.windows["test:1"].position, initial);
    assert_eq!(d.windows["test:1"].size, size);
    d.outbox.borrow_mut().clear();
    d.controller_scroll_at("debug_ray:left", [1.2, 1.5, 0.], ray, [0., 12.])
        .unwrap();
    assert_eq!(d.focus.as_deref(), Some("test:2"));
    assert!(inputs(&d).is_empty());
    d.focus_applied = true;
    d.flush_pending_surface_input().unwrap();
    let events = inputs(&d);
    assert!(
        events
            .iter()
            .any(|p| p["kind"] == "scroll" && p["surface_id"] == "2" && p["dy"] == 12.)
    );
    // Other hand scrolling cannot steal a live legacy seat capture.
    d.ray_button([1.2, 1.5, 0.], ray, "press", "debug_ray:right", 273)
        .unwrap();
    d.outbox.borrow_mut().clear();
    d.controller_scroll_at("debug_ray:left", [0., 1.5, 0.], ray, [0., 12.])
        .unwrap();
    assert_eq!(d.focus.as_deref(), Some("test:2"));
    assert!(inputs(&d).is_empty());
    d.cancel("test complete");
}

#[test]
fn fingertip_requires_an_approach_and_cancels_a_sideways_escape() {
    let mut d = interaction_desktop();
    let mut scene = Scene::new([200., 100.], [0.2, 0.1], [0., 1.5, -0.35], "world_locked");
    scene.push(Widget::button("test", [0., 0., 200., 100.], "test", "test", "button.secondary"));
    d.peers.insert(1, peer(&d, 1, scene));
    let source = "controller_ray:left";
    let mut state = ButtonPoke::default();
    let mut poke = |d: &mut Desktop, x, z| {
        d.poke_button(&mut state, source, [x, 1.5, z], [0., 0., -0.07]).unwrap();
        d.has_pointer_capture(source)
    };
    assert!(!poke(&mut d, 0., -0.35)); // Already touching at first sight.
    assert!(!poke(&mut d, 0., -0.32));
    assert!(poke(&mut d, 0., -0.351));
    assert!(poke(&mut d, 0., -0.343)); // Contact jitter.
    assert!(!poke(&mut d, 0.15, -0.35));
    assert!(!poke(&mut d, 0., -0.35));
    assert!(!poke(&mut d, 0., -0.32));
    assert!(poke(&mut d, 0., -0.35));
    assert!(!poke(&mut d, 0., -0.32));
    assert!(inputs(&d).is_empty());
}

#[test]
fn component_scroll_requires_hovered_panel_threshold_and_cooldown() {
    let mut d = interaction_desktop();
    d.windows.clear();
    let mut scene = Scene::new([320., 100.], [0.32, 0.1], [0., 1.6, -1.7], "world_locked");
    scene.push(Widget::card(
        "panel",
        [0., 0., 320., 100.],
        "panel.background",
    ));
    scene.push(
        Widget::button(
            "page-next",
            [200., 20., 80., 50.],
            "next",
            "page-next",
            "button.secondary",
        )
        .parent("panel"),
    );
    d.peers.insert(1, peer(&d, 1, scene));
    let count = |d: &Desktop| d.stats["input_events"].as_u64().unwrap_or(0);
    assert!(
        d.controller_page_at(
            "controller_ray:left",
            [0., 1.6, 0.],
            [0., 0., -1.],
            [0.64, 0.]
        )
        .unwrap()
    );
    assert_eq!(count(&d), 0);
    assert!(
        d.controller_page_at(
            "controller_ray:left",
            [0., 1.6, 0.],
            [0., 0., -1.],
            [0.8, 0.]
        )
        .unwrap()
    );
    assert_eq!(count(&d), 2);
    d.controller_page_at(
        "controller_ray:left",
        [0., 1.6, 0.],
        [0., 0., -1.],
        [0.8, 0.],
    )
    .unwrap();
    assert_eq!(count(&d), 2);
    assert!(
        !d.controller_page_at(
            "controller_ray:right",
            [2., 1.6, 0.],
            [0., 0., -1.],
            [0.8, 0.]
        )
        .unwrap()
    );
    assert_eq!(count(&d), 2);
    // Wheel and stick share the same target selection and never scroll behind a panel.
    d.controller_scroll_at("mouse", [0., 1.6, 0.], [0., 0., -1.], [0., 12.]).unwrap();
    assert_eq!(count(&d), 4);
    d.controller_scroll_at("mouse", [0., 1.6, 0.], [0., 0., -1.], [0., 12.]).unwrap();
    assert_eq!(count(&d), 4);
}

#[test]
fn presets_and_field_limits_preserve_task_input_and_idle_rasters() {
    use xr_component_ipc::{AetherPreset, AetherTheme, PanelLayer, PanelRoute};
    use xr_spatial_kit::controls;
    for fov in [[38., 22.], [100., 90.]] {
        let mut d = interaction_desktop();
        d.set_panel_field(fov).unwrap();
        attach_dialog(&mut d);
        let mut scene = Scene::new([720., 420.], [0.72, 0.42], [0., 1.5, -1.7], "world_locked");
        controls::panel(
            &mut scene,
            Widget::horizon_panel("task", [720., 420.], [0.72, 0.42], 0., 8., 1.7),
            "zhiwei",
            "glass",
            PanelRoute::new(PanelLayer::Task, &[], false),
        );
        scene.push(
            Widget::button(
                "send",
                [24., 24., 180., 60.],
                "Send",
                "send",
                "dock.pill-on",
            )
            .parent("task"),
        );
        scene.push(
            Widget::horizon_panel("keys", [1240., 408.], [1.2, 0.395], 0., -11.5, 1.65).managed(
                "keyboard",
                PanelRoute::new(PanelLayer::Keyboard, &[], false),
            ),
        );
        let mut p = peer(&d, 2, scene);
        let head = d.horizon_head.unwrap();
        Desktop::freeze_spawn_frames(&mut p, head, d.panel_field());
        let elevation = |f: &hyperspace_scene::spatial::Frame, v| {
            let [x, y, z] = sub(f.point([f.logical[0] * 0.5, v], 0.), head.0);
            y.atan2(x.hypot(z)).to_degrees()
        };
        let task = p.spawn_frames["task"];
        let keys = p.spawn_frames["keys"];
        for frame in [task, keys] {
            assert!(elevation(&frame, 0.) < fov[1] * 0.5);
            assert!(elevation(&frame, frame.logical[1]) > -fov[1] * 0.5);
            let [x, _, z] = sub(frame.point([0., 0.], 0.), head.0);
            assert!(x.atan2(-z).to_degrees().abs() < fov[0] * 0.5);
        }
        assert!(elevation(&task, task.logical[1]) > elevation(&keys, 0.));
        d.commit_navigation(&p, &p.nodes);
        d.peers.insert(2, p);
        let mut paints = BTreeSet::new();
        for id in AetherPreset::ALL {
            let theme = AetherTheme::Official { id };
            if d.aether_theme().is_none() {
                d.configure_aether(theme, &AetherPreset::ALL, true).unwrap();
            } else {
                d.publish_aether_theme(theme);
            }
            let start = Instant::now();
            let (panels, _) = d
                .panels(xr_shell_raster::rasterize, false)
                .unwrap()
                .unwrap();
            let elapsed = start.elapsed();
            for key in ["window:test:1", "window:test:3"] {
                assert!(panels.iter().any(|p| p.id == key));
            }
            assert_eq!(
                panels.iter().any(|p| p.id == "window:test:2"),
                fov[0] == 100.
            );
            let send = panels.iter().find(|p| p.id == "node:2:send").unwrap();
            let data = send.bgra.read();
            assert_eq!(data.len(), (send.width * send.height * 4) as usize);
            assert!(data.iter().any(|pixel| *pixel != 0));
            paints.insert(data.to_vec());
            drop(data);
            let idle = Instant::now();
            for _ in 0..240 {
                assert!(
                    d.panels(xr_shell_raster::rasterize, false)
                        .unwrap()
                        .is_none()
                );
            }
            println!(
                "P96 {id:?} {fov:?} rebuild_us={} idle_240_ns={}",
                elapsed.as_micros(),
                idle.elapsed().as_nanos()
            );
            close(d.peers[&2].spawn_frames["task"].position, task.position);
        }
        assert!(paints.len() > 1, "the palette must reach the raster cache");
        if d.orbit.is_some() {
            d.rotate_orbit(true).unwrap();
            assert!(d.window_frame("test:2", 0).is_some());
            assert!(d.window_frame("test:3", 0).is_none());
            d.rotate_orbit(false).unwrap();
            assert!(d.window_frame("test:3", 0).is_some());
        }
    }
}

#[test]
fn managed_input_uses_the_committed_panel_and_keeps_the_keyboard_clear() {
    use xr_component_ipc::{PanelLayer, PanelRoute};
    let mut d = interaction_desktop();
    d.set_panel_field([38., 22.]).unwrap();
    let mut scene = Scene::new([760., 700.], [0.76, 0.7], [0., 1.5, -1.72], "world_locked");
    scene.policy = taskbar::POLICY.to_string();
    scene.push(Widget::button("tray", [10., 10., 52., 52.], "", "open", "dock.pill"));
    let route = PanelRoute::new(PanelLayer::Quick, &["wifi", "detail"], false);
    scene.push(Widget::horizon_panel("center", [760., 700.], [0.76, 0.7], -10., 10., 1.72)
        .managed("control", route.clone()));
    scene.push(Widget::horizon_panel("keys", [1240., 408.], [1.2, 0.395], 0., -11.5, 1.65)
        .managed("keyboard", PanelRoute::new(PanelLayer::Keyboard, &[], false)));
    let mut p = peer(&d, 2, scene);
    let client = d.listener.accept().unwrap().unwrap();
    navigation::Navigation::validate(&p, &p.nodes).unwrap();
    let head = d.horizon_head.unwrap();
    Desktop::freeze_spawn_frames(&mut p, head, d.panel_field());
    let bounds = |id: &str| {
        let frame = &p.spawn_frames[id];
        let elevation = |v: f32| {
            let [x, y, z] = sub(frame.point([frame.logical[0] * 0.5, v], 0.), head.0);
            y.atan2(x.hypot(z)).to_degrees()
        };
        [elevation(0.), elevation(frame.logical[1])]
    };
    let page = bounds("center");
    let keys = bounds("keys");
    assert!(page[0] < 11. && page[1] > keys[0] && keys[1] > -11.);
    assert!(d.node_frame(&p, &p.nodes["tray"]).is_some());
    d.commit_navigation(&p, &p.nodes);
    assert!(d.node_frame(&p, &p.nodes["tray"]).is_none());
    d.peers.insert(2, p);
    d.controller_back().unwrap();
    let command = client.recv(100).unwrap().unwrap().message;
    assert_eq!(command["payload"]["panel"], "keyboard");
    assert_eq!(command["payload"]["intent"], "hide");
    let mut p = d.peers.remove(&2).unwrap();
    let mut nodes = p.nodes.clone();
    nodes.remove("keys");
    nodes.get_mut("center").unwrap().navigation.as_mut().unwrap().modal = true;
    d.commit_navigation(&p, &nodes);
    assert!(d.node_frame(&p, &nodes["tray"]).is_some());
    p.nodes = nodes;
    d.peers.insert(2, p);
    d.host_key(1, true).unwrap();
    d.host_key(1, true).unwrap();
    d.host_key(1, false).unwrap();
    let command = client.recv(100).unwrap().unwrap().message;
    assert_eq!(command["payload"]["intent"], "back");
    assert!(!route.accepts(&command["payload"]));
    assert!(client.recv(0).unwrap().is_none());
    assert!(inputs(&d).is_empty());
    d.navigation.remove(2);
    d.controller_back().unwrap();
    let events = inputs(&d);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["keycode"], 1);
    assert_eq!(events[1]["pressed"], false);
}

#[test]
fn keyboard_uses_window_controls_and_curved_ray_geometry() {
    let mut d = interaction_desktop();
    d.windows.clear();
    let mut scene = Scene::new([1000., 280.], [1., 0.28], [0., 1.5, -1.6], "world_locked");
    let mut keyboard = Widget::horizon_panel("keyboard", [1000., 280.], [1., 0.28], 0., -10., 1.6);
    keyboard.action_id = format!("{}keyboard", xr_protocols::PANEL_WINDOW_CONTROLS);
    scene.push(keyboard);
    scene.push(
        Widget::card("background", [0., 0., 1000., 280.], "panel.background").parent("keyboard"),
    );
    for (id, x) in [("key-a", 50.), ("key-b", 850.)] {
        scene.push(
            Widget::button(id, [x, 50., 100., 50.], id, "key:30", "keyboard.key")
                .parent("background"),
        );
    }
    let mut p = peer(&d, 2, scene);
    let client = d.listener.accept().unwrap().unwrap();
    let head = d.horizon_head.unwrap();
    Desktop::freeze_spawn_frames(&mut p, head, [None;2]);
    d.peers.insert(2, p);
    let k = "component:2:keyboard";
    let panel = |d: &Desktop| d.manipulation_frame(k).unwrap();
    let key = |d: &Desktop, id: &str| d.node_frame(&d.peers[&2], &d.peers[&2].nodes[id]).unwrap();
    let handle = |d: &Desktop, id: &str| d.companion_frame(k, id).unwrap().position;
    let origin = head.0;
    let direction = |point| {
        let delta = sub(point, origin);
        scale(delta, 1. / dot(delta, delta).sqrt())
    };
    let left = "debug_ray:left";
    let right = "debug_ray:right";
    let original = panel(&d);
    let start = handle(&d, "grab");
    let end = add(start, [0.20, 0.06, 0.]);
    d.ray(origin, direction(start), "press", left).unwrap();
    d.ray(origin, direction(end), "drag", left).unwrap();
    d.ray(origin, direction(end), "release", left).unwrap();
    let moved = panel(&d);
    assert!(moved.position[0] > 0.1);
    assert_eq!(moved.size, original.size);

    // Both resize corners share the window's capture path.
    let start = handle(&d, "resize-right");
    let end = add(start, scale(moved.right, 0.20));
    d.ray(origin, direction(start), "press", left).unwrap();
    d.ray(origin, direction(end), "drag", left).unwrap();
    let larger = panel(&d);
    assert!(larger.size[0] > moved.size[0] * 1.1);
    assert!((larger.size[0] / larger.size[1] - moved.size[0] / moved.size[1]).abs() < 0.00001);
    d.cancel_pointer(left, "tracking lost");
    assert_eq!(panel(&d).size, moved.size);
    close(panel(&d).position, moved.position);
    let start = handle(&d, "resize-left");
    let end = add(start, scale(moved.right, 0.15));
    d.ray(origin, direction(start), "press", left).unwrap();
    d.ray(origin, direction(end), "release", left).unwrap();
    assert!(panel(&d).size[0] < moved.size[0]);

    // Grips can begin over actual keys, without generating a key press.
    let a = key(&d, "key-a").position;
    let b = key(&d, "key-b").position;
    d.ray_squeeze(origin, direction(a), "press", left).unwrap();
    d.ray_squeeze(origin, direction(b), "press", right).unwrap();
    assert!(d.bimanual.contains_key(k));
    let size = panel(&d).size;
    let b = add(b, scale(moved.right, 0.16));
    d.ray_squeeze(origin, direction(b), "drag", right).unwrap();
    assert!(panel(&d).size[0] > size[0]);
    d.ray_squeeze(origin, direction(b), "release", right)
        .unwrap();
    d.ray_squeeze(origin, direction(a), "release", left)
        .unwrap();
    assert!(d.captures.is_empty());
    assert!(inputs(&d).is_empty());

    let orb = handle(&d, "orb");
    d.ray(origin, direction(orb), "hover", left).unwrap();
    // The resting hand outside the panel must leave the other hand’s menu usable.
    d.ray(origin, [0., 1., 0.], "hover", right).unwrap();
    let curve = handle(&d, "curve");
    for _ in 0..2 {
        let previously_curved = panel(&d).curve > 0.;
        d.ray(origin, direction(curve), "press", left).unwrap();
        d.ray(origin, direction(curve), "release", left).unwrap();
        assert_ne!(panel(&d).curve > 0., previously_curved);
        let a = key(&d, "key-a");
        assert_eq!(a.curve > 0., !previously_curved);
        d.ray(origin, direction(a.position), "press", left).unwrap();
        assert!(matches!(&d.captures[left].target, Target::Node(2, id) if id == "key-a"));
        d.ray(origin, direction(a.position), "release", left)
            .unwrap();
    }
    let frame = panel(&d);
    Desktop::freeze_spawn_frames(d.peers.get_mut(&2).unwrap(), head, [None;2]);
    close(panel(&d).position, frame.position);
    assert_eq!(panel(&d).size, frame.size);

    let close_button = handle(&d, "close");
    d.ray(origin, direction(close_button), "press", left)
        .unwrap();
    d.ray(origin, direction(close_button), "release", left)
        .unwrap();
    let command = std::iter::from_fn(|| client.recv(0).unwrap())
        .find(|p| p.message["type"] == "ComponentCommand")
        .unwrap();
    assert_eq!(command.message["payload"]["panel"], "keyboard");
    assert_eq!(command.message["payload"]["intent"], "hide");
}

#[test]
fn windowless_files_preserves_transparency_and_shared_curved_controls() {
    let dir = std::env::temp_dir().join(format!(
        "xr-files-ornaments-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), true).unwrap();
    let window = Window {
        owner: 1,
        state: json!({"app_id":"org.openkylin.XRFiles","role":"toplevel","workspace":0,"mapped":true,"width":1600,"height":900}),
        width: 1600,
        height: 900,
        pixels: Arc::new(PanelPixels::owned(vec![0; 1600 * 900 * 4])),
        position: [0., 1.6, -1.8],
        rotation: [0.; 3],
        placed: true,
        size: [1.7422222 * 1.8 / 1.24, 0.98 * 1.8 / 1.24],
        frame: 1,
        last_submission: 1,
        opaque: false,
        minimized: false,
        curved: true,
    };
    d.windows.insert("test:1".into(), window.clone());
    d.focus = Some("test:1".into());
    let layout = d.layout(0, 32);
    let items = layout["items"].as_array().unwrap();
    let files = items.iter().find(|i| i["id"] == "window:test:1").unwrap();
    assert_eq!(files["rim_width_px"], 0.);
    assert_eq!(files["rim_alpha"], 0.);
    assert_eq!(files["material"], 0.);
    assert!(files["curve_radius_m"].as_f64().unwrap() > 0.);
    assert!(!items.iter().any(|i| i["id"] == "shadow:window:test:1"));
    for kind in [
        "grab",
        "orb",
        "curve",
        "close",
        "minimize",
        "resize-left",
        "resize-right",
    ] {
        assert!(
            items.iter().any(|i| i["id"] == format!("{kind}:test:1")),
            "missing {kind}"
        );
    }
    // A normal 2D application keeps its existing decoration contract.
    let mut ordinary = window;
    ordinary.state["app_id"] = json!("org.gnome.Pluma");
    d.windows.insert("test:2".into(), ordinary);
    let ordinary_layout = d.layout(0, 32);
    let items = ordinary_layout["items"].as_array().unwrap();
    let ordinary = items.iter().find(|i| i["id"] == "window:test:2").unwrap();
    assert_eq!(ordinary["rim_width_px"], 1.5);
    assert!(items.iter().any(|i| i["id"] == "shadow:window:test:2"));
    d.windows.clear();
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn application_feedback_follows_focused_controller_and_expires_on_cancel() {
    let dir = std::env::temp_dir().join(format!(
        "xr-feedback-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), true).unwrap();
    d.windows.insert(
        "test:1".into(),
        Window {
            owner: 1,
            state: json!({"app_id":"org.openkylin.XRFiles","role":"toplevel"}),
            width: 0,
            height: 0,
            pixels: Arc::default(),
            position: [0.; 3],
            rotation: [0.; 3],
            placed: false,
            size: [1.; 2],
            frame: 0,
            last_submission: 0,
            opaque: false,
            minimized: false,
            curved: false,
        },
    );
    d.focus = Some("test:1".into());
    d.focus_applied = true;
    d.surface_feedback_source = Some((
        "test:1".into(),
        "controller_ray:right".into(),
        Instant::now(),
    ));
    assert!(!d.queue_application_feedback("other.app", "hover").unwrap());
    assert!(
        d.queue_application_feedback("org.openkylin.XRFiles", "hover")
            .unwrap()
    );
    assert_eq!(d.take_application_feedback("controller_ray:left"), None);
    assert_eq!(
        d.take_application_feedback("controller_ray:right"),
        Some((0.12, 7))
    );
    assert_eq!(d.take_application_feedback("controller_ray:right"), None);
    assert!(
        d.queue_application_feedback("org.openkylin.XRFiles", "context")
            .unwrap()
    );
    d.cancel_source("controller_ray:right", "source changed");
    assert_eq!(d.take_application_feedback("controller_ray:right"), None);
    d.surface_feedback_source = Some(("test:1".into(), "mouse".into(), Instant::now()));
    assert!(
        !d.queue_application_feedback("org.openkylin.XRFiles", "hover")
            .unwrap()
    );
    d.surface_feedback_source = Some((
        "test:1".into(),
        "controller_ray:left".into(),
        Instant::now() - Duration::from_secs(1),
    ));
    assert!(
        !d.queue_application_feedback("org.openkylin.XRFiles", "hover")
            .unwrap()
    );
    drop(d);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn single_window_trial_keeps_grab_geometry_and_reuses_client_pixels() {
    let mut d = interaction_desktop();
    d.single_window_trial = true;
    d.focus_applied = false;
    let two = d.panel_poses();
    assert!(two.iter().any(|p| p.id == "window:test:2"));
    assert!(two.len() > 2);
    d.remove_window("test:2").unwrap();
    assert_eq!(d.focus_quad_window(), None);
    let pending = d.panel_poses();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].border, 0.0);
    d.focus_applied = true;
    assert_eq!(d.focus_quad_window(), Some("test:1"));
    let (panels, _) = d
        .panels(xr_shell_raster::rasterize, false)
        .unwrap()
        .unwrap();
    let [panel] = panels else {
        panic!("trial must draw one client surface")
    };
    let pixels = Arc::clone(&panel.bgra);
    assert!(Arc::ptr_eq(&pixels, &d.windows["test:1"].pixels));
    let before = d.panel_poses().pop().unwrap().frame;
    let direction = [0., 0., -1.];
    d.ray_squeeze([0., 1.5, 0.], direction, "press", "controller_ray:left")
        .unwrap();
    d.ray_squeeze([0.2, 1.5, 0.], direction, "drag", "controller_ray:left")
        .unwrap();
    let poses = d.panel_poses();
    assert_eq!(poses.len(), 1);
    assert_ne!(poses[0].frame.position, before.position);
    assert!(Arc::ptr_eq(&pixels, &d.windows["test:1"].pixels));
    assert!(inputs(&d).is_empty());

    let mut popup = d.windows["test:1"].clone();
    popup.state = json!({"role":"popup","parent_surface_id":"1","surface_id":"3","window_server_generation":"test"});
    d.windows.insert("test:3".into(), popup);
    let with_popup = d.panel_poses();
    assert!(with_popup.iter().any(|p| p.id == "window:test:3"));
    assert!(
        with_popup
            .iter()
            .any(|p| p.id == "window:test:1" && p.border > 0.)
    );
    assert!(with_popup.len() > 2);
}

#[test]
fn animated_move_preserves_window_pixels_and_retires_on_removal() {
    let mut d = interaction_desktop();
    let key = "test:1";
    let start = d.windows[key].position;
    let pixels = Arc::clone(&d.windows[key].pixels);
    // Exercise an unobstructed path. The other window sits to the right.
    let target = [-1.0, 1.5, -1.5];
    let intent = json!({"intent":"move","window_server_generation":"test","surface_id":"1","position_m":target});
    d.dirty = false;
    d.window_intent(intent.clone()).unwrap();
    d.animate(0.1);
    let middle = d.windows[key].position;
    assert_ne!(start, middle);
    assert_ne!(middle, target);
    d.animate(0.23);
    assert_eq!(d.windows[key].position, target);
    assert!(d.moves.is_empty() && !d.dirty);
    assert!(Arc::ptr_eq(&pixels, &d.windows[key].pixels));
    assert!(inputs(&d).is_empty());
    d.window_intent(intent).unwrap();
    d.remove_window(key).unwrap();
    d.animate(0.1);
    assert!(d.moves.is_empty());
}

#[test]
fn layout_is_atomic_and_undo_resumes_an_interrupted_move_without_repainting() {
    let mut d = interaction_desktop();
    let place = |id: &str, x: f32| json!({"surface_id":id, "window_server_generation":"test","position_m":[x,1.5,-1.5]});
    let layout = |a, b| json!({"intent":"layout","windows":[a,b]});
    let undo = || json!({"intent":"undo"});
    let start = d.windows["test:2"].position;
    let pixels = Arc::clone(&d.windows["test:1"].pixels);
    d.dirty = false;
    assert!(
        d.window_intent(layout(place("1", 1.), place("3", 2.)))
            .is_err()
    );
    assert!(
        d.window_intent(layout(place("1", 1.), place("1", 2.)))
            .is_err()
    );
    assert!(d.moves.is_empty() && d.window_intent(undo()).is_err());
    let mut first = place("1", -1.);
    first["intent"] = json!("move");
    d.window_intent(first).unwrap();
    d.animate(0.1);
    let middle = d.windows["test:1"].position;
    d.window_intent(layout(place("1", 1.), place("2", 2.)))
        .unwrap();
    d.animate(0.4);
    d.window_intent(undo()).unwrap();
    assert_eq!(d.windows["test:1"].position, middle);
    assert_eq!(d.windows["test:2"].position, start);
    d.animate(0.23);
    assert_eq!(d.windows["test:1"].position, [-1., 1.5, -1.5]);
    assert!(Arc::ptr_eq(&pixels, &d.windows["test:1"].pixels));
    assert!(!d.dirty && inputs(&d).is_empty());
    d.window_intent(layout(place("1", 1.), place("2", 2.)))
        .unwrap();
    d.remove_window("test:2").unwrap();
    d.window_intent(undo()).unwrap();
    assert_eq!(d.windows["test:1"].position, [0., 1.5, -1.5]);
    assert!(d.window_intent(undo()).is_err());
}

#[test]
fn narrow_orbit_rotates_real_windows_and_restores_wide_geometry() {
    let mut d = interaction_desktop();
    let first = d.windows["test:1"].position;
    let second = d.windows["test:2"].position;
    let size = d.windows["test:1"].size;
    d.observe_view_bounds([-23., 23.]).unwrap();
    d.animate(0.4);
    let poses = d.panel_poses();
    let active = poses.iter().find(|p| p.id == "window:test:1").unwrap();
    assert!(!poses.iter().any(|p| p.id == "window:test:2"));
    let angle = 2. * (active.frame.size[0] / 3.6).atan().to_degrees();
    assert!((0.75 * 46. ..=0.85 * 46.).contains(&angle));
    let edge = poses.iter().find(|p| p.id == "orbit:next").unwrap();
    let origin = d.horizon_head.unwrap().0;
    let ray = sub(edge.frame.position, origin);
    let ray = scale(ray, dot(ray, ray).sqrt().recip());
    d.ray_button(origin, ray, "press", "controller_ray:right", 272)
        .unwrap();
    d.ray_button(origin, ray, "release", "controller_ray:right", 272)
        .unwrap();
    assert_eq!(d.focus.as_deref(), Some("test:2"));
    d.observe_view_bounds([-19., 19.]).unwrap();
    assert!(!d.panel_poses().iter().any(|p| p.id.starts_with("orbit:")));
    d.window_intent(json!({"intent":"orbit","direction":"previous"}))
        .unwrap();
    d.animate(0.4);
    assert_eq!(d.focus.as_deref(), Some("test:1"));
    assert!(d.panel_poses().iter().any(|p| p.id == "window:test:1"));
    assert!(inputs(&d).is_empty());
    d.observe_view_bounds([-30., 30.]).unwrap();
    assert_eq!(d.windows["test:1"].position, first);
    assert_eq!(d.windows["test:1"].size, size);
    assert_eq!(d.windows["test:2"].position, second);
    assert!(d.panel_poses().iter().any(|p| p.id == "window:test:2"));
}

#[test]
fn superseded_focus_acknowledgement_never_applies_to_the_new_owner() {
    let mut d = interaction_desktop();
    d.set_focus(Some("test:2".into())).unwrap();
    let previous = d.focus_epoch;
    d.set_focus(None).unwrap();
    let current = d.focus_epoch;
    assert!(d.acknowledge_focus(current, None, true).is_err());
    assert!(d.acknowledge_focus(previous, Some("1"), true).is_err());
    d.acknowledge_focus(previous, Some("2"), true).unwrap();
    assert!(!d.focus_applied);
    assert!(d.acknowledge_focus(previous, Some("2"), true).is_err());
    d.acknowledge_focus(current, None, true).unwrap();
    assert!(d.focus_applied);
}

#[test]
fn scene_keeps_imported_buffers_out_of_the_raster_panel_cache() {
    use hyperspace_scene::SurfaceSource;
    let mut d = interaction_desktop();
    d.external_windows.insert("test:1".into(), u32::from_le_bytes(*b"XR24"));
    let geometry = d.panel_poses();
    let source = |id: &str| &geometry.iter().find(|s| s.id == id).unwrap().source;
    assert_eq!(
        source("window:test:1"),
        &SurfaceSource::ImportedBuffer("window:test:1".into())
    );
    assert_eq!(source("window:test:2"), &SurfaceSource::PanelRaster);
    assert!(
        geometry
            .iter()
            .any(|s| s.source == SurfaceSource::AnalyticGlass)
    );
    assert!(
        geometry
            .iter()
            .any(|s| s.source == SurfaceSource::ShadowMask)
    );
    let (panels, _) = d
        .panels(xr_shell_raster::rasterize, false)
        .unwrap()
        .unwrap();
    assert!(!panels.iter().any(|p| p.id == "window:test:1"));
    assert!(panels.iter().any(|p| p.id == "window:test:2"));
    let dir = d.path.parent().unwrap().to_owned();
    drop(d);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn direct_shell_panel_keeps_paint_and_hits_on_the_same_curved_island() {
    let mut d = interaction_desktop();
    d.use_direct_shell_panels();
    let mut scene = Scene::new([340., 72.], [0.34, 0.072], [0., 1.2, -1.5], taskbar::POLICY);
    scene.push(
        Widget::spatial_group(
            "ribbon",
            taskbar::SIDE_LOGICAL,
            taskbar::SIDE_SIZE,
            taskbar::LEFT_POSITION,
        )
        .with_spatial_policy(taskbar::POLICY)
        .with_rotation(taskbar::ROTATION),
    );
    scene.push(Widget::card("tray", [0., 0., 340., 72.], "dock.background").parent("ribbon"));
    scene.push(
        Widget::button(
            "action",
            [15., 16., 75., 40.],
            "Action",
            "ui:test",
            "button.primary",
        )
        .parent("ribbon"),
    );
    d.peers.insert(1, peer(&d, 1, scene));
    d.changed();

    let id = "shell-panel:component:1:ribbon";
    let panels = d
        .panels(xr_shell_raster::rasterize, false)
        .unwrap()
        .unwrap()
        .0;
    let paint = Arc::clone(&panels.iter().find(|p| p.id == id).unwrap().bgra);
    // The background and action are siblings. The action ID sorts first,
    // but its face must remain visible and receive the physical ray.
    let panel = panels.iter().find(|p| p.id == id).unwrap();
    let pixels = paint.read();
    let sample = |x: usize| {
        let at = ((panel.height as usize / 2) * panel.width as usize
            + x * panel.width as usize / 340) * 4;
        [pixels[at], pixels[at + 1], pixels[at + 2]]
    };
    let difference: u32 = sample(80).into_iter().zip(sample(120))
        .map(|(a, b)| u32::from(a.abs_diff(b))).sum();
    assert!(difference > 100, "button face covered by its background");
    drop(pixels);
    assert!(!panels.iter().any(|p| p.id.starts_with("node:1:")));

    let geometry = d.panel_poses();
    assert_eq!(
        geometry
            .iter()
            .filter(|g| g.id.starts_with("shell-panel:"))
            .count(),
        1
    );
    let batch = geometry.iter().find(|g| g.id == id).unwrap().frame;
    let peer = &d.peers[&1];
    let control = d.node_frame(peer, &peer.nodes["action"]).unwrap();
    let uv = [52.5, 36.];
    let at = batch.point(uv, 0.);
    close(control.position, at);
    let normal = batch.normal_at(uv);
    let origin = add(at, scale(normal, 1.));
    let source = "controller_ray:right";
    assert_eq!(d.pointer_target(source, origin, scale(normal, -1.)).as_deref(), Some("node:1:action"));
    d.ray_controller_select(origin, scale(normal, -1.), "press", source).unwrap();
    assert!(d.has_pointer_capture(source));
    d.ray_controller_select(origin, scale(normal, -1.), "release", source).unwrap();
    assert!(!d.has_pointer_capture(source));

    let (xy, _) = control
        .project(add(at, scale(normal, 0.4)), scale(normal, -1.))
        .unwrap();
    assert!((xy[0] - 37.5).abs() < 0.001 && (xy[1] - 20.).abs() < 0.001);

    d.changed();
    let updated = d
        .panels(xr_shell_raster::rasterize, false)
        .unwrap()
        .unwrap()
        .0;
    assert!(Arc::ptr_eq(
        &paint,
        &updated.iter().find(|p| p.id == id).unwrap().bgra
    ));
    let dir = d.path.parent().unwrap().to_owned();
    drop(d);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn cached_cognitive_panel_repaints_only_on_change_and_leaves_focused_window_direct() {
    use xr_component_ipc::{CognitiveWidgetSurface, WidgetDelta};
    let mut d = interaction_desktop();
    d.use_direct_shell_panels();
    d.cache_applet_panels = true;
    d.observe_horizon_head([0., 1.6, 0.], [0., 0., 0., 1.]);
    d.observe_view_bounds([-50., 50.]).unwrap();
    let focus=d.focus.clone().unwrap();
    d.external_windows.insert(focus.clone(), u32::from_le_bytes(*b"XR24"));
    let mut own=peer(&d,7, Scene::new([1.;2],[1.;2],[0.;3],"world_locked"));
    own.role=Some(Role::CognitiveAgent);
    d.upsert_cognitive_surface(&mut own,serde_json::from_value::<CognitiveWidgetSurface>(json!({
        "surface_id":"task","material":"lumen.mist_card","size_preset":"compact_pill",
        "widgets":[{"kind":"status_chip","binding":"progress"}],"data_model":{"progress":"First"}
    })).unwrap()).unwrap();
    d.peers.insert(own.id,own);
    let id="shell-panel:component:7:agent-widget:task";
    let paint=|d:&mut Desktop|{
        d.panels(xr_shell_raster::rasterize,false).unwrap();
        d.prepared_panels().iter().find(|p|p.id==id).unwrap().bgra.clone()
    };
    let initial=paint(&mut d);
    d.changed();
    assert!(Arc::ptr_eq(&initial,&paint(&mut d)));
    let geometry=d.panel_poses();
    assert_eq!(geometry.iter().filter(|g|g.id==id).count(),1);
    assert!(geometry.iter().any(|g|g.source==hyperspace_scene::SurfaceSource::ImportedBuffer(format!("window:{focus}"))));
    assert!(!geometry.iter().any(|g|g.id.starts_with("node:7:agent-widget:task:")));
    let mut own=d.peers.remove(&7).unwrap();
    d.patch_cognitive_surface(&mut own,serde_json::from_value::<WidgetDelta>(json!({
        "surface_id":"task","patch":[{"op":"replace","path":"/data_model/progress","value":"Next"}]
    })).unwrap()).unwrap();
    d.peers.insert(7,own);
    assert!(!Arc::ptr_eq(&initial,&paint(&mut d)));
    let own=d.peers.remove(&7).unwrap();
    d.disconnect(&own).unwrap();
    assert!(!d.panel_poses().iter().any(|g|g.id==id));
    let dir=d.path.parent().unwrap().to_owned();
    drop(d);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn host_pointer_keeps_capture_and_releases_keys_before_handoff() {
    let mut d = interaction_desktop();
    let source = HOST_POINTER_SOURCE;
    let controller = "controller_ray:right";
    let origin = [0., 1.5, 0.];
    let center = [0., 0., -1.];
    let ray = [1.2, 0., -1.5];
    let other = scale(ray, dot(ray, ray).sqrt().recip());
    d.ray_button(origin, center, "press", source, 272).unwrap();
    assert!(d.host_pointer_visible());
    assert!(d.has_pointer_capture(source));
    d.host_key(30, true).unwrap();

    d.ray_button(origin, other, "press", controller, 272)
        .unwrap();
    assert!(!d.has_pointer_capture(controller));
    assert_eq!(d.focus.as_deref(), Some("test:1"));

    d.ray_button(origin, other, "release", source, 272).unwrap();
    assert!(!d.has_pointer_capture(source));
    d.ray_button(origin, other, "press", controller, 272)
        .unwrap();
    assert!(!d.host_pointer_visible());
    assert!(d.has_pointer_capture(controller));
    assert_eq!(d.focus.as_deref(), Some("test:2"));
    let outbox = d.outbox.borrow();
    let release = outbox
        .iter()
        .position(|(_, kind, value)| {
            kind == "SurfaceInput"
                && value["kind"] == "key"
                && value["keycode"] == 30
                && value["pressed"] == false
                && value["surface_id"] == "1"
        })
        .unwrap();
    let new_focus = outbox
        .iter()
        .position(|(_, kind, value)| kind == "FocusChanged" && value["surface_id"] == "2")
        .unwrap();
    assert!(release < new_focus);
    drop(outbox);

    d.acknowledge_focus(d.focus_epoch, Some("2"), true).unwrap();
    d.host_key(30, false).unwrap();
    assert_eq!(
        inputs(&d)
            .iter()
            .filter(|event| event["kind"] == "key")
            .count(),
        2
    );
    d.ray(origin, center, "hover", source).unwrap();
    d.controller_scroll_at(source, origin, center, [0., 48.])
        .unwrap();
    assert!(!d.host_pointer_visible());
    assert_eq!(d.focus.as_deref(), Some("test:2"));
    d.ray_button(origin, other, "release", controller, 272)
        .unwrap();
    d.ray(origin, center, "hover", source).unwrap();
    assert!(d.host_pointer_visible());
    d.ray_button(origin, center, "press", source, 272).unwrap();
    d.acknowledge_focus(d.focus_epoch, Some("1"), true).unwrap();
    d.ray_button(origin, center, "release", source, 272)
        .unwrap();
    assert_eq!(d.focus.as_deref(), Some("test:1"));
    d.host_key(31, true).unwrap();
    d.host_focus(false).unwrap();
    assert!(!d.host_pointer_visible());
    assert!(d.focus.is_none());
    assert!(inputs(&d).iter().any(|event| event["keycode"] == 31
        && event["pressed"] == false
        && event["surface_id"] == "1"));

    let dir = d.path.parent().unwrap().to_owned();
    drop(d);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn only_the_settled_panorama_can_repaint_clients() {
    let mut d = interaction_desktop();
    d.synchronize_appearance_with_scan();
    let theme = |id| AetherTheme::Official { id };
    d.configure_aether(theme(AetherPreset::Qingkong), &[AetherPreset::Qingkong, AetherPreset::Liuxia, AetherPreset::Xingye], false).unwrap();
    let initial_palette = d.palette_revision;
    d.publish_aether_theme(theme(AetherPreset::Liuxia));
    let superseded = d.aether_revision();
    d.publish_aether_theme(theme(AetherPreset::Xingye));
    d.finish_aether_transition(superseded);
    assert_eq!(d.palette_revision, initial_palette);
    assert!(d.palette_pending);
    d.finish_aether_transition(d.aether_revision());
    assert!(!d.palette_pending);
    assert_eq!(d.palette_revision, initial_palette + 1);
}

#[test]
fn cognitive_layout_staggers_placed_windows_and_undo_restores_the_same_frame_theme() {
    use xr_component_ipc::{CognitivePlacement, CognitivePose};

    let mut d = interaction_desktop();
    let initial = AetherTheme::Official {
        id: AetherPreset::Qingkong,
    };
    let new = AetherTheme::Official {
        id: AetherPreset::Liuxia,
    };
    d.configure_aether(
        initial.clone(),
        &[AetherPreset::Qingkong, AetherPreset::Liuxia],
        false,
    )
    .unwrap();
    d.observe_view_bounds([-50., 50.]).unwrap();
    let before = [
        (d.windows["test:1"].position, d.windows["test:1"].size),
        (d.windows["test:2"].position, d.windows["test:2"].size),
    ];

    let layout = |second: &str| {
        let place = |target: &str, yaw_deg, start_ms| CognitivePlacement {
            target: target.into(),
            pose: CognitivePose {
                yaw_deg,
                pitch_deg: 0.,
                distance_m: 1.5,
            },
            width_deg: 24.,
            start_ms,
            visible: true,
        };
        CognitiveTransaction {
            placements: vec![place("surface-test.1", 18., 0), place(second, -18., 40)],
            theme: Some(new.clone()),
        }
    };
    assert!(
        d.apply_cognitive_transaction(layout("surface-test.3"))
            .is_err()
    );
    assert_eq!(d.aether_theme(), Some(&initial));
    assert!(d.moves.is_empty());
    d.apply_cognitive_transaction(layout("surface-test.2"))
        .unwrap();
    assert_eq!(d.aether_theme(), Some(&new));
    d.animate(0.02);
    assert_ne!(d.windows["test:1"].position, before[0].0);
    close(d.windows["test:2"].position, before[1].0);
    d.animate(0.04);
    assert_ne!(d.windows["test:2"].position, before[1].0);

    d.undo_layout().unwrap();
    assert_eq!(d.aether_theme(), Some(&initial));
    assert_eq!(d.aether_restore_serial(), 1);
    for (i, key) in ["test:1", "test:2"].into_iter().enumerate() {
        assert_eq!((d.windows[key].position, d.windows[key].size), before[i]);
    }
    assert!(d.moves.is_empty());
}

#[test]
fn semantic_tap_socket_is_idle_and_coalesces_workspace_changes() {
    let dir = std::env::temp_dir().join(format!(
        "xr-semantic-tap-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), false).unwrap();
    let connect = |d: &mut Desktop, endpoint: &str, role: Role, capabilities: &[&str]| {
        let socket = SeqPacket::connect(&d.path).unwrap();
        socket
            .send(
                &json!({
                    "type":"Hello", "request_id":"1", "payload":{
                        "protocol_major":2, "endpoint":endpoint, "role":role.name(),
                        "required_capabilities":capabilities, "optional_capabilities":[]
                    }
                }),
                &[],
            )
            .unwrap();
        d.tick().unwrap();
        let welcome = socket.recv(0).unwrap().unwrap().message;
        assert_eq!(welcome["type"], "Welcome");
        (socket, welcome["payload"].clone())
    };
    let send = |socket: &SeqPacket, welcome: &Value, kind: &str, id: &str, payload: Value| {
        socket
            .send(
                &json!({
                    "type":kind,"request_id":id,"payload":payload,
                    "session_generation":welcome["session_generation"],
                    "component_id":welcome["component_id"],
                    "component_generation":welcome["component_generation"]
                }),
                &[],
            )
            .unwrap();
    };
    let (tap, tap_identity) = connect(
        &mut d,
        "tap",
        Role::CognitiveAgent,
        &["core.v1", "scene.semantic-tap.v1"],
    );
    send(
        &tap,
        &tap_identity,
        "SubscribeSemanticScene",
        "2",
        json!({}),
    );
    d.tick().unwrap();
    let first = tap.recv(0).unwrap().unwrap();
    assert_eq!(first.message["type"], "SemanticScene");
    assert_eq!(first.message["payload"]["active_workspace"], 0);
    assert!(first.fds.is_empty());

    let (shell, shell_identity) = connect(
        &mut d,
        "shell",
        Role::ShellChrome,
        &["core.v1", "workspace.v1"],
    );
    std::thread::sleep(Duration::from_millis(210));
    d.tick().unwrap();
    assert!(tap.recv(0).unwrap().is_none());
    send(
        &shell,
        &shell_identity,
        "WorkspaceIntent",
        "2",
        json!({"workspace":1}),
    );
    d.tick().unwrap();
    assert_eq!(
        tap.recv(0).unwrap().unwrap().message["payload"]["active_workspace"],
        1
    );
    send(
        &shell,
        &shell_identity,
        "WorkspaceIntent",
        "3",
        json!({"workspace":2}),
    );
    d.tick().unwrap();
    assert!(tap.recv(0).unwrap().is_none());
    send(
        &shell,
        &shell_identity,
        "WorkspaceIntent",
        "4",
        json!({"workspace":3}),
    );
    d.tick().unwrap();
    std::thread::sleep(Duration::from_millis(210));
    d.tick().unwrap();
    assert_eq!(
        tap.recv(0).unwrap().unwrap().message["payload"]["active_workspace"],
        3
    );
    assert!(tap.recv(0).unwrap().is_none());
}

#[test]
fn passive_orbit_delta_reuses_geometry_and_disconnect_reclaims_the_native_scene() {
    use xr_component_ipc::{CognitiveWidgetSurface, WidgetDelta};

    let dir = std::env::temp_dir().join(format!(
        "xr-orbit-card-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), false).unwrap();
    d.observe_horizon_head([0., 1.6, 0.], [0., 0., 0., 1.]);
    d.observe_view_bounds([-50., 50.]).unwrap();
    let mut own = peer(&d, 1, Scene::new([1.; 2], [1.; 2], [0.; 3], "world_locked"));
    own.role = Some(Role::CognitiveAgent);
    d.upsert_cognitive_surface(
        &mut own,
        serde_json::from_value::<CognitiveWidgetSurface>(json!({
            "surface_id": "task",
            "material": "lumen.mist_card",
            "size_preset": "compact_pill",
            "widgets": [{"kind":"status_chip","binding":"progress"}],
            "data_model": {"progress":"Indexing 1/3"}
        }))
        .unwrap(),
    )
    .unwrap();
    d.peers.insert(own.id, own);
    d.panels(xr_shell_raster::rasterize, false).unwrap();
    let before = d.panel_poses();
    let raster = d
        .prepared_panels()
        .iter()
        .find(|p| p.id == "node:1:agent-widget:task:label:0")
        .unwrap()
        .bgra
        .clone();
    assert_eq!(
        before
            .iter()
            .filter(|p| p.id == "node:1:agent-widget:task:background:0")
            .count(),
        1
    );

    let mut own = d.peers.remove(&1).unwrap();
    d.patch_cognitive_surface(
        &mut own,
        serde_json::from_value::<WidgetDelta>(json!({
            "surface_id":"task",
            "patch":[{"op":"replace","path":"/data_model/progress","value":"Indexing 2/3"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let updated = &own.nodes["agent-widget:task:label:0"];
    assert_eq!(updated.text, "Indexing 2/3");
    d.peers.insert(own.id, own);

    d.panels(xr_shell_raster::rasterize, false).unwrap();
    let after = d.panel_poses();
    assert!(
        before
            .iter()
            .zip(&after)
            .all(|(a, b)| a.id == b.id && a.frame == b.frame)
    );
    assert_eq!(before.len(), after.len());
    let new_raster = &d
        .prepared_panels()
        .iter()
        .find(|p| p.id == "node:1:agent-widget:task:label:0")
        .unwrap()
        .bgra;
    assert!(!Arc::ptr_eq(&raster, new_raster));

    let removed = d.peers.remove(&1).unwrap();
    d.disconnect(&removed).unwrap();
    drop(removed);
    d.panels(xr_shell_raster::rasterize, false).unwrap();
    assert!(d.prepared_panels().is_empty());
    assert!(d.panel_poses().is_empty());
}

#[test]
fn interactive_widget_routes_a_captured_release_and_expiry_retires_capture() {
    let dir = std::env::temp_dir().join(format!(
        "xr-widget-input-{}-{}",
        std::process::id(),
        monotonic()
    ));
    let mut d = Desktop::new(&dir.join("shell.sock"), false).unwrap();
    d.set_ui_anchor(Some([0.; 3]));
    d.set_xr_focus(true);
    let eye = [0., 1.6, 0.];
    d.observe_horizon_head(eye, [0., 0., 0., 1.]);
    d.observe_view_bounds([-50., 50.]).unwrap();
    let socket = SeqPacket::connect(&d.path).unwrap();
    socket
        .send(
            &json!({"type":"Hello","request_id":"1","payload":{
                "protocol_major":2,"endpoint":"widget-test","role":"cognitive_agent",
                "required_capabilities":["core.v1","scene.cognitive-widget.v1"],"optional_capabilities":[]
            }}),
            &[],
        )
        .unwrap();
    d.tick().unwrap();
    let welcome = socket.recv(0).unwrap().unwrap().message;
    assert_eq!(welcome["type"], "Welcome");
    let identity = &welcome["payload"];
    let id = identity["component_id"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    socket
        .send(
            &json!({"type":"CognitiveWidgetSurface","request_id":"2",
                "session_generation":identity["session_generation"],
                "component_id":identity["component_id"],
                "component_generation":identity["component_generation"],
                "payload":{
                    "surface_id":"settings","material":"lumen.mist_card","size_preset":"compact_pill",
                    "ttl_ms":1000,"data_model":{"enabled":false},
                    "widgets":[{"kind":"toggle_pill","label":"Local mode","binding":"enabled",
                        "action":"switch","hit_deg":2.2}]
                }
            }),
            &[],
        )
        .unwrap();
    d.tick().unwrap();
    assert_eq!(
        socket.recv(0).unwrap().unwrap().message["type"],
        "CognitiveWidgetApplied"
    );
    let key = "agent-widget:settings:control:0";
    let widget = &d.peers[&id];
    let frame = d.node_frame(widget, &widget.nodes[key]).unwrap();
    let delta = sub(frame.position, eye);
    let ray = scale(delta, dot(delta, delta).sqrt().recip());
    d.ray(eye, ray, "press", "controller_ray:left").unwrap();
    assert!(d.has_pointer_capture("controller_ray:left"));
    assert!(socket.recv(0).unwrap().is_none());
    d.ray(eye, ray, "release", "controller_ray:left").unwrap();
    let action = socket.recv(0).unwrap().unwrap().message;
    assert_eq!(action["type"], "CognitiveWidgetAction");
    assert_eq!(
        action["payload"],
        json!({"surface_id":"settings","action":"switch","value":true})
    );

    d.ray(eye, ray, "press", "controller_ray:left").unwrap();
    let mut peer = d.peers.remove(&id).unwrap();
    d.refresh_cognitive_surfaces(&mut peer, Instant::now() + Duration::from_secs(2));
    assert!(peer.nodes.is_empty());
    assert!(!d.has_pointer_capture("controller_ray:left"));
    assert!(socket.recv(0).unwrap().is_none());
}

#[test]
fn dock_clearance_includes_window_buttons_for_different_aspects() {
    use xr_spatial_kit::taskbar;
    let eye = [0., 1.6, 0.];
    let dock_top = (taskbar::EYE_TO_CENTER[1] + taskbar::CENTER_SIZE[1] * 0.5)
        .atan2(taskbar::RADIUS_M + taskbar::CENTER_SIZE[1] * 0.5);
    for logical in [[800., 600.], [600., 900.], [320., 240.]] {
        let size = [1.2, 1.2 * logical[1] / logical[0]];
        let centre = Desktop::above_dock(eye, [0.5, 0.9, -2.], size, logical);
        let frame = hyperspace_scene::spatial::Frame::new(
            centre, size, logical, hyperspace_scene::spatial::user_facing(centre, eye),
        );
        let p = frame.point([logical[0] * 0.5, logical[1] + 48.], 0.008);
        assert!(((p[1] - eye[1]).atan2(p[0].hypot(p[2])) - dock_top).to_degrees() >= 3.);
    }
}

#[test]
fn newly_mapped_wide_window_is_visible_from_the_current_heading() {
    use hyperspace_scene::spatial::{Frame, sub, user_facing};
    let eye = [0.3, 1.6, 0.2];
    let head = (eye, [0., 1., 0., 0.]); // turned away from tracking origin
    let logical = [1024., 768.];
    let size = [1.59, 1.1];
    let mut placed = Vec::new();
    for index in 0..5 {
        let position = Desktop::spawn_position(head, size, logical, &placed);
        let ray = sub(position, eye);
        if index == 0 { assert!(ray[2] > 0. && ray[0].abs() < 0.001); }
        assert!((dot(ray, ray).sqrt() - 1.8).abs() < 0.001);
        assert!(placed.iter().all(|f| {
            f.project(eye, ray).is_none_or(|(xy, t)| !f.inside(xy) || t > 1.)
        }));
        placed.push(Frame::new(position, size, logical, user_facing(position, eye)));
    }
}

#[test]
fn immersive_menu_owns_visible_hits_until_the_session_exits() {
    let mut desktop = interaction_desktop();
    desktop.use_direct_shell_panels();
    let eye = [0., 1.5, 0.];
    let desktop_geometry = desktop.panel_poses();
    assert!(!desktop_geometry.is_empty());

    desktop.set_opaque_session(Some(17));
    assert!(desktop.panel_poses().is_empty());
    assert!(desktop.pointer_target("virtual:right", eye, [0., 0., -1.]).is_none());
    assert!(desktop.toggle_immersive_menu().unwrap());
    desktop.tick().unwrap();
    assert_eq!(desktop.overlay_session(), Some(17));
    let peer = &desktop.peers[&IMMERSIVE_MENU];
    let button = desktop.node_frame(peer, &peer.nodes["exit-immersive"]).unwrap();
    let delta = sub(button.position, eye);
    let ray = scale(delta, dot(delta, delta).sqrt().recip());
    for phase in ["press", "release"] {
        desktop.replay_ray(eye, ray, phase, "virtual:right").unwrap();
    }
    assert_eq!(desktop.exit_session.take(), Some(17));
    assert!(desktop.toggle_immersive_menu().unwrap());
    assert!(desktop.panel_poses().is_empty());
    desktop.set_opaque_session(None);
    assert!(desktop.panel_poses() == desktop_geometry);
}

#[test]
fn simultaneous_theme_pickers_keep_distinct_selection_tiles() {
    use xr_component_ipc::{AetherPreset, AetherTheme};
    // Exercise the WM cache without requiring the installed environment artwork.
    fn raster(
        _: hyperspace_scene::Tile<'_>,
        _: [u32; 2],
        [w, h]: [u32; 2],
        _: &Theme,
    ) -> Result<Vec<u8>> {
        Ok(vec![0; (w * h * 4) as usize])
    }
    let mut desktop = interaction_desktop();
    desktop.use_direct_shell_panels();
    desktop
        .configure_aether(
            AetherTheme::Official {
                id: AetherPreset::Qingkong,
            },
            &AetherPreset::ALL,
            true,
        )
        .unwrap();
    for (id, group, width, height) in [
        (4, "control-space", 147., 86.),
        (5, "settings-panel", 134., 88.),
    ] {
        let mut scene = Scene::new([720., 420.], [0.72, 0.42], [0., 1.5, -1.5], "world_locked");
        scene.push(Widget::horizon_panel(
            group,
            [720., 420.],
            [0.72, 0.42],
            0.,
            0.,
            1.5,
        ));
        xr_spatial_kit::controls::cover(
            &mut scene,
            group,
            [0., 0., width, height],
            "qingkong",
            "晴空",
            true,
            true,
        );
        let mut owner = peer(&desktop, id, scene);
        if id == 5 {
            owner.endpoint = "xr-settings".into();
            owner.role = Some(Role::SpatialApplet);
        }
        Desktop::freeze_spawn_frames(&mut owner, desktop.horizon_head.unwrap(), [None;2]);
        desktop.peers.insert(id, owner);
        desktop.changed();
        desktop.panels(raster, false).unwrap();
    }
    for _ in 0..2 {
        let geometry = desktop.panel_poses();
        let ids: BTreeSet<_> = geometry
            .iter()
            .filter(|g| g.id.starts_with("aether-selection:"))
            .map(|g| g.id.as_str())
            .collect();
        assert_eq!(ids.len(), 2);
        let panels = desktop.prepared_panels();
        for id in ids {
            let panel = panels.iter().find(|p| p.id == id).unwrap();
            assert_eq!(
                panel.bgra.read().len(),
                (panel.width * panel.height * 4) as usize
            );
        }
        desktop.changed();
        desktop.panels(raster, false).unwrap();
    }
    let dir = desktop.path.parent().unwrap().to_owned();
    drop(desktop);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn compact_budget_shelves_overflow_and_keeps_the_restored_window() {
    let mut d = interaction_desktop();
    d.density = hyperspace_scene::backend::DesktopDensity::Compact;
    let template = d.windows["test:1"].clone();
    d.windows.clear();
    for id in 1..=6 {
        let mut w = template.clone();
        w.state["mapped"] = true.into();
        w.state["surface_id"] = id.to_string().into();
        if id == 6 { w.state["workspace"] = 1.into(); }
        d.windows.insert(format!("test:{id}"), w);
    }
    d.focus = Some("test:5".into());
    d.enforce_window_budget();
    assert_eq!(d.windows.values().filter(|w| !w.minimized).count(), 4);
    assert!(d.windows["test:1"].minimized && d.windows["test:2"].minimized && !d.windows["test:6"].minimized);
    d.set_focus(Some("test:1".into())).unwrap();
    d.enforce_window_budget();
    assert!(!d.windows["test:1"].minimized && d.windows["test:2"].minimized);
}
