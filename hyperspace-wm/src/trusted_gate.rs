// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use sha2::{Digest, Sha256};
use std::{io::Read, os::fd::AsFd};
use xr_component_ipc::{
    TrustedSnapshotApproval, TrustedSnapshotPending, TrustedSnapshotRequest, TrustedSnapshotResult,
    sealed_snapshot,
};
use xr_spatial_kit::Widget;

pub(super) const PANEL_OWNER: u64 = 0;
pub(super) const PANEL: &str = "protected-snapshot-panel";
const APPROVE: &str = "protected-approve";
const CANCEL: &str = "protected-cancel";
const APPROVAL_TTL: Duration = Duration::from_secs(20);
const COLLECTION_TTL: Duration = Duration::from_secs(5);
const MAX_SNAPSHOT_PIXELS: u32 = 3840 * 2160;

pub(super) struct Pending {
    owner: u64,
    target: String,
    operation_sha256: String,
    expires: Instant,
    focus_epoch: u64,
    pressed: Option<(String, bool)>,
    receipt: Option<String>,
}

pub(super) struct SynapsePrompt {
    digest: String,
    expires: Instant,
    focus_epoch: u64,
    pressed: Option<(String, bool)>,
}

pub(super) fn inherited_synapse_channel() -> Result<Option<SeqPacket>> {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, Ordering};
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    let Some(raw) = std::env::var_os("XR_SYNAPSE_GATE_FD") else {
        return Ok(None);
    };
    let fd: i32 = raw.to_str().context("invalid Synapse fd")?.parse()?;
    ensure!(fd >= 3, "invalid Synapse gate fd");
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Ok(None);
    }
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == 0,
        "invalid Synapse gate descriptor"
    );
    Ok(Some(SeqPacket::from_connected_fd(unsafe {
        OwnedFd::from_raw_fd(fd)
    })?))
}

fn fresh_receipt() -> Result<String> {
    let mut bytes = [0u8; 24];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl Desktop {
    fn audit_snapshot(&mut self, outcome: &'static str) {
        self.snapshot_event_sequence = self.snapshot_event_sequence.saturating_add(1);
        if self.snapshot_events.len() == 64 {
            self.snapshot_events.pop_front();
        }
        self.snapshot_events
            .push_back((self.snapshot_event_sequence, outcome));
    }

    pub fn physical_approval_pending(&self) -> bool {
        self.peers.contains_key(&PANEL_OWNER)
            && (self.trusted_snapshot.as_ref().is_some_and(|pending| pending.receipt.is_none())
                || self.synapse_prompt.is_some())
    }

    /// The owning compositor registers the native OpenXR action seat.
    pub fn attach_trusted_controller_seat(&mut self) {
        self.trusted_controller_seat = !self.debug;
    }

    /// Loss of the physical seat invalidates pending approvals, including uncollected receipts.
    pub fn detach_trusted_controller_seat(&mut self) -> Result<()> {
        self.trusted_controller_seat = false;
        self.finish_synapse_gate(false);
        self.cancel_trusted_snapshot()
    }

    pub(super) fn request_trusted_snapshot(
        &mut self,
        peer: &Peer,
        request: &str,
        intent: TrustedSnapshotRequest,
    ) -> Result<()> {
        ensure!(self.snapshot_access, "snapshot access disabled");
        ensure!(
            self.focused && !self.single_window_trial && !self.debug,
            "trusted controller seat is unavailable"
        );
        ensure!(
            self.trusted_snapshot.is_none() && self.synapse_prompt.is_none(),
            "a protected approval is already pending"
        );
        let key = self.focus.clone().context("no focused snapshot target")?;
        ensure!(
            intent.surface_id == super::cognitive::surface_id(&key),
            "snapshot target must be the currently focused surface"
        );
        let window = self.windows.get(&key).context("focused surface expired")?;
        self.contiguous_snapshot_window(window, &key)?;
        let title: String = window.state["title"]
            .as_str()
            .or_else(|| window.state["app_id"].as_str())
            .filter(|title| !title.is_empty())
            .unwrap_or("当前窗口")
            .chars()
            .filter(|ch| !ch.is_control())
            .take(48)
            .collect();
        if !self.trusted_controller_seat {
            // The caller still receives a rejection and no pending operation. Throttle
            // this non-interactive notice independently of the calling agent/connection.
            if self
                .last_seat_notice
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
            {
                let mut panel = self.protected_panel(
                    "窗口快照未授权",
                    &title,
                    "未连接物理手柄。连接后可重新申请。",
                )?;
                panel.nodes.remove(APPROVE);
                panel.nodes.remove(CANCEL);
                self.peers.insert(PANEL_OWNER, panel);
                self.last_seat_notice = Some(Instant::now());
                self.audit_snapshot("physical_controller_unavailable");
                self.changed();
            }
            anyhow::bail!("trusted controller seat is unavailable");
        }
        let operation_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                "xr-single-window-snapshot.v1",
                &self.session,
                peer.id,
                self.focus_epoch,
                &intent.surface_id,
            ))?)
        );
        let panel = self.protected_panel("允许读取一张窗口快照？", &title, "")?;
        peer.send(
            &self.session,
            "TrustedSnapshotPending",
            request,
            serde_json::to_value(TrustedSnapshotPending {
                operation_sha256: operation_sha256.clone(),
            })?,
        )?;
        self.audit_snapshot("requested");
        self.cancel("protected confirmation opened");
        self.peers.insert(PANEL_OWNER, panel);
        self.trusted_snapshot = Some(Pending {
            owner: peer.id,
            target: key,
            operation_sha256,
            expires: Instant::now() + APPROVAL_TTL,
            focus_epoch: self.focus_epoch,
            pressed: None,
            receipt: None,
        });
        self.changed();
        Ok(())
    }

    /// Display the real panel renderer in a virtual desktop without creating an
    /// operation, a snapshot, a transferable receipt or a Synapse request.
    pub fn rehearse_gate(&mut self) -> Result<()> {
        ensure!(
            self.debug
                && !self.trusted_controller_seat
                && self.trusted_snapshot.is_none()
                && self.synapse_prompt.is_none(),
            "rehearsal requires an isolated desktop"
        );
        let panel =
            self.protected_panel("授权交互演练", "隔离回放 · 窗口快照", "本次演练不授予权限")?;
        self.cancel("rehearsal opened");
        self.peers.insert(PANEL_OWNER, panel);
        self.changed();
        Ok(())
    }

    pub(super) fn rehearsal_hit(&mut self, target: &str) -> bool {
        if self.debug
            && !self.trusted_controller_seat
            && self.trusted_snapshot.is_none()
            && self.synapse_prompt.is_none()
            && matches!(target, APPROVE | CANCEL)
        {
            self.audit_snapshot(if target == APPROVE {
                "rehearsal_selected"
            } else {
                "rehearsal_cancelled"
            });
            self.close_gate_panel();
            true
        } else {
            false
        }
    }

    fn protected_panel(&self, heading: &str, target: &str, destination: &str) -> Result<Peer> {
        let angular_width = self
            .cognitive_fov()
            .context("display aperture unavailable")?;
        ensure!(
            angular_width >= 30.,
            "display aperture cannot fit the protected panel"
        );
        let logical = [520., 204.];
        let nodes = [
            Widget::horizon_panel(PANEL, logical, [0.48, 0.188], 0., -5., 0.86),
            Widget::card(
                "protected-background",
                [0., 0., 520., 204.],
                "protected.panel",
            )
            .parent(PANEL),
            Widget::text(
                "protected-title",
                [24., 18., 472., 34.],
                &format!("⚠  {heading}"),
                "text.primary",
            )
            .parent(PANEL),
            Widget::text(
                "protected-target",
                [24., 54., 472., 32.],
                target,
                "text.primary",
            )
            .parent(PANEL),
            Widget::text(
                "protected-destination",
                [24., 87., 472., 32.],
                destination,
                "text.primary",
            )
            .parent(PANEL),
            Widget::button(
                CANCEL,
                [24., 124., 228., 56.],
                "取消",
                "protected:cancel",
                "button.secondary",
            )
            .parent(PANEL),
            Widget::button(
                APPROVE,
                [268., 124., 228., 56.],
                "允许一次",
                "protected:approve",
                "button.primary",
            )
            .parent(PANEL),
        ];
        self.local_panel(PANEL_OWNER, Role::ProtectedPanelShell, nodes)
    }

    pub(super) fn local_panel(&self, id: u64, role: Role, nodes: impl IntoIterator<Item = Widget>) -> Result<Peer> {
        let head = self.horizon_head.context("binocular pose unavailable")?;
        let mut panel = Peer {
            socket: None,
            id,
            generation: self.session.clone(),
            endpoint: role.name().into(),
            role: Some(role),
            capabilities: Vec::new(),
            revision: 0,
            widget_surfaces: BTreeMap::new(),
            nodes: BTreeMap::new(),
            spawn_frames: BTreeMap::new(),
            root: Root::default(),
            used_buffers: UsedSnapshotIds::default(),
        };
        for widget in nodes {
            let node: Node = serde_json::from_value(widget.upsert())?;
            panel.nodes.insert(node.node_id.clone(), node);
        }
        Self::freeze_spawn_frames(&mut panel, head,self.panel_field());
        Ok(panel)
    }

    fn finish_synapse_gate(&mut self, approved: bool) {
        if let Some(prompt) = self.synapse_prompt.take() {
            self.close_gate_panel();
            if let Some(channel) = &self.synapse_channel {
                let _ = channel.send_nowait(
                    &json!({"op":"decision","digest":prompt.digest,"approved":approved}),
                );
            }
        }
    }

    pub(super) fn poll_synapse_gate(&mut self) {
        if self.synapse_prompt.as_ref().is_some_and(|gate| {
            !self.focused || self.focus_epoch != gate.focus_epoch || Instant::now() >= gate.expires
        }) {
            self.finish_synapse_gate(false);
        }
        let Some(channel) = &self.synapse_channel else {
            return;
        };
        let packet = match channel.recv(0) {
            Ok(Some(packet)) if packet.fds.is_empty() => packet,
            Ok(None) => return,
            _ => {
                self.synapse_channel = None;
                self.finish_synapse_gate(false);
                return;
            }
        };
        let msg = &packet.message;
        let Some(digest) = msg["digest"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        else {
            return;
        };
        if msg["op"] == "cancel" {
            if self
                .synapse_prompt
                .as_ref()
                .is_some_and(|p| p.digest == digest)
            {
                self.synapse_prompt = None;
                self.close_gate_panel();
            }
            return;
        }
        let panel = (|| -> Result<Peer> {
            ensure!(
                msg["op"] == "prompt"
                    && self.trusted_controller_seat
                    && self.focused
                    && !self.single_window_trial
                    && self.trusted_snapshot.is_none()
                    && self.synapse_prompt.is_none(),
                "gate unavailable"
            );
            let heading = match msg["action"].as_str() {
                Some("pair") => "配对此设备？",
                Some("send_file") => "发送此文件？",
                Some("microphone") => "允许一次麦克风透传？",
                Some("clipboard") => "发送敏感剪贴板？",
                _ => anyhow::bail!("unknown protected operation"),
            };
            let label = |key: &str| -> Result<&str> {
                msg[key]
                    .as_str()
                    .filter(|s| {
                        (1..=14).contains(&s.chars().count())
                            && s.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c))
                    })
                    .context("invalid gate label")
            };
            let fingerprint = |key: &str| -> Result<&str> {
                msg[key]
                    .as_str()
                    .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                    .map(|s| &s[..12])
                    .context("invalid fingerprint")
            };
            self.protected_panel(
                &format!("⚠  {heading}"),
                &format!(
                    "{} · {}",
                    label("resource")?,
                    fingerprint("resource_digest")?
                ),
                &format!(
                    "→ {} · {}",
                    label("destination")?,
                    fingerprint("peer_digest")?
                ),
            )
        })();
        match panel {
            Ok(panel) => {
                self.cancel("protected confirmation opened");
                self.peers.insert(PANEL_OWNER, panel);
                self.synapse_prompt = Some(SynapsePrompt {
                    digest: digest.into(),
                    expires: Instant::now() + APPROVAL_TTL,
                    focus_epoch: self.focus_epoch,
                    pressed: None,
                });
                self.changed();
            }
            Err(_) => {
                let _ =
                    channel.send_nowait(&json!({"op":"decision","digest":digest,"approved":false}));
            }
        }
    }

    fn contiguous_snapshot_window(&self, window: &Window, key: &str) -> Result<()> {
        ensure!(
            self.visible_window(window),
            "snapshot target is not visible"
        );
        ensure!(
            !self.external_windows.contains_key(key),
            "the active DMA-BUF backend does not expose an authorized readback provider"
        );
        ensure!(
            window.frame != 0
                && window.width > 0
                && window.height > 0
                && window
                    .width
                    .checked_mul(window.height)
                    .is_some_and(|n| n <= MAX_SNAPSHOT_PIXELS),
            "snapshot target has no supported frame"
        );
        Ok(())
    }

    fn close_gate_panel(&mut self) {
        if self.peers.remove(&PANEL_OWNER).is_some() {
            self.changed();
        }
    }

    pub(super) fn expire_trusted_snapshot(&mut self) -> Result<()> {
        if let Some(at) = self.last_seat_notice {
            // Only the blocked notice lacks the two decision controls. A later
            // genuine request may already have replaced it.
            if at.elapsed() >= Duration::from_secs(30) {
                self.last_seat_notice = None;
            }
            if at.elapsed() >= Duration::from_secs(6)
                && self
                    .peers
                    .get(&PANEL_OWNER)
                    .is_some_and(|p| !p.nodes.contains_key(APPROVE))
            {
                self.close_gate_panel();
            }
        }
        if self.trusted_snapshot.as_ref().is_some_and(|gate| {
            !self.focused
                || self.focus_epoch != gate.focus_epoch
                || Instant::now() >= gate.expires
                || !self.windows.contains_key(&gate.target)
        }) {
            self.cancel_trusted_snapshot()?;
        }
        Ok(())
    }

    pub(super) fn cancel_trusted_snapshot(&mut self) -> Result<()> {
        if let Some(gate) = self.trusted_snapshot.take() {
            self.audit_snapshot("cancelled");
            self.close_gate_panel();
            self.send_gate_event(
                gate.owner,
                "TrustedSnapshotCancelled",
                json!({"operation_sha256":gate.operation_sha256}),
            )?;
        }
        Ok(())
    }

    pub(super) fn cancel_trusted_snapshot_if_owned(&mut self, owner: u64) {
        if self
            .trusted_snapshot
            .as_ref()
            .is_some_and(|gate| gate.owner == owner)
        {
            self.trusted_snapshot = None;
            self.audit_snapshot("disconnected");
            self.close_gate_panel();
        }
    }

    pub(super) fn cancel_trusted_press(&mut self, source: &str) {
        if let Some(gate) = &mut self.synapse_prompt
            && gate
                .pressed
                .as_ref()
                .is_some_and(|(owner, _)| owner == source)
        {
            gate.pressed = None;
        }
        if let Some(gate) = &mut self.trusted_snapshot
            && gate
                .pressed
                .as_ref()
                .is_some_and(|(owner, _)| owner == source)
        {
            gate.pressed = None;
        }
    }

    pub(super) fn trusted_snapshot_controller_hit(
        &mut self,
        target: Option<&str>,
        phase: &str,
        source: &str,
    ) -> Result<()> {
        self.expire_trusted_snapshot()?;
        if self.synapse_prompt.as_ref().is_some_and(|p| {
            !self.focused || self.focus_epoch != p.focus_epoch || Instant::now() >= p.expires
        }) {
            self.finish_synapse_gate(false);
            return Ok(());
        }
        let pressed = if let Some(gate) = &mut self.synapse_prompt {
            &mut gate.pressed
        } else if let Some(gate) = &mut self.trusted_snapshot {
            if gate.receipt.is_some() {
                return Ok(());
            }
            &mut gate.pressed
        } else {
            return Ok(());
        };
        let button = match target {
            Some(APPROVE) => Some(true),
            Some(CANCEL) => Some(false),
            _ => None,
        };
        if phase == "press" && pressed.is_none() {
            *pressed = button.map(|button| (source.into(), button));
        }
        if !pressed.as_ref().is_some_and(|(owner, _)| owner == source) {
            return Ok(());
        }
        if phase == "drag" && pressed.as_ref().map(|(_, button)| *button) != button {
            *pressed = None;
        }
        if phase != "release" {
            return Ok(());
        }
        let Some((_, pressed_button)) = pressed.take() else {
            return Ok(());
        };
        if button != Some(pressed_button) {
            return Ok(());
        }
        if self.synapse_prompt.is_some() {
            self.finish_synapse_gate(pressed_button);
            return Ok(());
        }
        let Some(gate) = &mut self.trusted_snapshot else {
            return Ok(());
        };
        if !pressed_button {
            return self.cancel_trusted_snapshot();
        }
        let receipt = fresh_receipt()?;
        let approval = TrustedSnapshotApproval {
            operation_sha256: gate.operation_sha256.clone(),
            receipt: receipt.clone(),
        };
        gate.receipt = Some(receipt);
        gate.expires = Instant::now() + COLLECTION_TTL;
        let owner = gate.owner;
        self.audit_snapshot("approved");
        self.close_gate_panel();
        self.send_gate_event(
            owner,
            "TrustedSnapshotApproved",
            serde_json::to_value(approval)?,
        )?;
        Ok(())
    }

    fn send_gate_event(&mut self, owner: u64, kind: &str, payload: Value) -> Result<()> {
        let Some(peer) = self.peers.get(&owner) else {
            self.cancel_trusted_snapshot_if_owned(owner);
            return Ok(());
        };
        if let Err(error) = peer.send_event(&self.session, kind, payload) {
            eprintln!("XR_TRUSTED_GATE_EVENT_FAILED owner={owner} error={error:#}");
            if let Some(peer) = self.peers.remove(&owner) {
                self.disconnect(&peer)?;
            }
        }
        Ok(())
    }

    pub(super) fn collect_trusted_snapshot(
        &mut self,
        peer: &Peer,
        request: &str,
        approval: TrustedSnapshotApproval,
    ) -> Result<()> {
        let gate = self
            .trusted_snapshot
            .as_ref()
            .context("no pending snapshot approval")?;
        ensure!(
            gate.owner == peer.id
                && self.focused
                && gate.focus_epoch == self.focus_epoch
                && Instant::now() < gate.expires
                && gate.operation_sha256 == approval.operation_sha256
                && gate.receipt.as_deref() == Some(approval.receipt.as_str()),
            "snapshot approval is invalid or expired"
        );
        let gate = self
            .trusted_snapshot
            .take()
            .context("snapshot approval consumed")?;
        let window = self
            .windows
            .get(&gate.target)
            .context("snapshot surface expired")?;
        self.contiguous_snapshot_window(window, &gate.target)?;
        let stride = window.width * 4;
        let pixels = window.pixels.read();
        ensure!(
            pixels.len() == stride as usize * window.height as usize,
            "snapshot frame does not match its negotiated dimensions"
        );
        // The owned WM frame is read exactly once, after approval was consumed.
        let fd = unsafe {
            sealed_snapshot(
                pixels.as_ptr(),
                stride as usize,
                &[[0, 0, window.width as i32, window.height as i32]],
            )?
        };
        let readonly = fs::File::open(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .context("reopen sealed snapshot read-only")?;
        let payload = serde_json::to_value(TrustedSnapshotResult {
            operation_sha256: gate.operation_sha256,
            width: window.width,
            height: window.height,
            stride,
            frame: window.frame,
        })?;
        let packet = peer.envelope(&self.session, "TrustedSnapshotResult", request, payload);
        peer.socket()?
            .send_fds_nowait(&packet, &[readonly.as_fd()])?;
        drop(pixels);
        self.audit_snapshot("delivered");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_snapshot_survives_real_socket_handoff_and_is_single_use() {
        let dir = std::env::temp_dir().join(format!(
            "xr-trusted-snapshot-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let mut desktop = Desktop::new(&dir.join("shell.sock"), false).unwrap();
        desktop.attach_trusted_controller_seat();
        desktop.set_xr_focus(true);
        desktop.set_ui_anchor(Some([0.; 3]));
        let eye = [0., 1.6, 0.];
        desktop.observe_horizon_head(eye, [0., 0., 0., 1.]);
        desktop.observe_view_bounds([-50., 50.]).unwrap();
        let image = (1..=16).collect::<Vec<u8>>();
        let key = "7:4".to_owned();
        desktop.windows.insert(
            key.clone(),
            Window {
                owner: 7,
                state: json!({"title":"Snapshot test window","role":"toplevel","mapped":true}),
                width: 2,
                height: 2,
                pixels: Arc::new(PanelPixels::owned(image.clone())),
                position: [0., 1.6, -2.],
                rotation: [0.; 3],
                placed: true,
                size: [0.6, 0.6],
                frame: 4,
                last_submission: 4,
                opaque: true,
                minimized: false,
                curved: false,
            },
        );
        desktop.focus = Some(key);
        let connection = SeqPacket::connect(&desktop.path).unwrap();
        connection.send(&json!({"type":"Hello","request_id":"1","payload":{
            "protocol_major":2,"endpoint":"snapshot-test","role":Role::CognitiveAgent.name(),
            "required_capabilities":["core.v1","trusted-snapshot.v1"],"optional_capabilities":[]
        }}), &[]).unwrap();
        desktop.tick().unwrap();
        let welcome = connection.recv(0).unwrap().unwrap().message;
        assert_eq!(welcome["type"], "Welcome");
        let send = |kind: &str, number: &str, payload: Value| {
            connection
                .send(
                    &json!({"type":kind,"request_id":number,"payload":payload,
                        "session_generation":welcome["payload"]["session_generation"],
                        "component_id":welcome["payload"]["component_id"],
                        "component_generation":welcome["payload"]["component_generation"]
                    }),
                    &[],
                )
                .unwrap();
        };
        desktop.detach_trusted_controller_seat().unwrap();
        send(
            "TrustedSnapshotRequest",
            "offline",
            json!({"surface_id":"surface-7.4"}),
        );
        desktop.tick().unwrap();
        let blocked = connection.recv(0).unwrap().unwrap();
        assert_eq!(blocked.message["type"], "Error");
        assert!(blocked.fds.is_empty() && desktop.trusted_snapshot.is_none());
        let notice = &desktop.peers[&PANEL_OWNER];
        assert!(!notice.nodes.contains_key(APPROVE) && !notice.nodes.contains_key(CANCEL));
        let started = desktop.last_seat_notice.unwrap();
        send(
            "TrustedSnapshotRequest",
            "retry",
            json!({"surface_id":"surface-7.4"}),
        );
        desktop.tick().unwrap();
        assert_eq!(
            connection.recv(0).unwrap().unwrap().message["type"],
            "Error"
        );
        assert_eq!(desktop.last_seat_notice, Some(started));
        desktop.last_seat_notice = Some(started - Duration::from_secs(7));
        desktop.tick().unwrap();
        assert!(!desktop.peers.contains_key(&PANEL_OWNER));
        desktop.attach_trusted_controller_seat();
        send(
            "TrustedSnapshotRequest",
            "2",
            json!({"surface_id":"surface-7.4"}),
        );
        desktop.tick().unwrap();
        let packet = connection.recv(0).unwrap().unwrap();
        assert_eq!(packet.message["type"], "TrustedSnapshotPending");
        assert!(packet.fds.is_empty());
        let digest = packet.message["payload"]["operation_sha256"].clone();
        send(
            "TrustedSnapshotCollect",
            "3",
            json!({"operation_sha256":digest,"receipt":"unissued"}),
        );
        desktop.tick().unwrap();
        let denied = connection.recv(0).unwrap().unwrap();
        assert_eq!(denied.message["type"], "Error");
        assert!(denied.fds.is_empty());
        assert!(Role::parse(Role::ProtectedPanelShell.name()).is_none());

        desktop.panels(xr_shell_raster::rasterize, false).unwrap();
        let button = desktop
            .panel_poses()
            .into_iter()
            .find(|panel| panel.id == "node:0:protected-approve")
            .unwrap();
        let direction = hyperspace_scene::spatial::sub(button.frame.position, eye);
        let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
        let direction = direction.map(|v| v / length);
        desktop
            .ray(eye, direction, "press", HOST_POINTER_SOURCE)
            .unwrap();
        desktop
            .ray(eye, direction, "release", HOST_POINTER_SOURCE)
            .unwrap();
        assert!(connection.recv(0).unwrap().is_none());
        desktop
            .ray_controller_select(eye, direction, "press", "controller_ray:right")
            .unwrap();
        desktop
            .ray_controller_select(eye, direction, "release", "controller_ray:right")
            .unwrap();
        let approved = connection.recv(0).unwrap().unwrap();
        assert_eq!(approved.message["type"], "TrustedSnapshotApproved");
        assert!(approved.fds.is_empty());
        assert_eq!(approved.message["payload"]["operation_sha256"], digest);
        let approval = approved.message["payload"].clone();
        send("TrustedSnapshotCollect", "4", approval.clone());
        desktop.tick().unwrap();
        let mut result = connection.recv(0).unwrap().unwrap();
        assert_eq!(result.message["type"], "TrustedSnapshotResult");
        assert_eq!(result.fds.len(), 1);
        let details: TrustedSnapshotResult =
            serde_json::from_value(result.message["payload"].take()).unwrap();
        let mut file = fs::File::from(result.fds.remove(0));
        details.verify_file(&file).unwrap();
        let mut readback = Vec::new();
        file.read_to_end(&mut readback).unwrap();
        assert_eq!(readback, image);
        send("TrustedSnapshotCollect", "5", approval);
        desktop.tick().unwrap();
        let denied = connection.recv(0).unwrap().unwrap();
        assert_eq!(denied.message["type"], "Error");
        assert!(denied.fds.is_empty());
        assert!(!desktop.peers.contains_key(&PANEL_OWNER));
        send(
            "TrustedSnapshotRequest",
            "6",
            json!({"surface_id":"surface-7.4"}),
        );
        desktop.tick().unwrap();
        let second = connection.recv(0).unwrap().unwrap();
        assert_eq!(second.message["type"], "TrustedSnapshotPending");
        desktop.trusted_snapshot.as_mut().unwrap().expires = Instant::now();
        desktop.tick().unwrap();
        let expired = connection.recv(0).unwrap().unwrap();
        assert_eq!(expired.message["type"], "TrustedSnapshotCancelled");
        assert!(expired.fds.is_empty());
        assert!(!desktop.peers.contains_key(&PANEL_OWNER));
        assert_eq!(
            desktop
                .snapshot_events
                .iter()
                .map(|(_, event)| *event)
                .collect::<Vec<_>>(),
            [
                "physical_controller_unavailable",
                "requested",
                "approved",
                "delivered",
                "requested",
                "cancelled"
            ]
        );
        drop(connection);
        drop(desktop);
        fs::remove_dir(dir).unwrap();
    }
}
