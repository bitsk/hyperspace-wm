// SPDX-License-Identifier: GPL-3.0-or-later
use crate::popup::{PopupBands, PopupSlot};
use anyhow::{Context, Result, bail, ensure};
use hyperspace_scene::{Panel, PanelPixels};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            fs::{DirBuilderExt, MetadataExt},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use xr_component_ipc::{
    AetherPreset, AetherTheme, CognitiveTransaction, DmabufFeedback, DmabufFrame, DmabufImage,
    Node, Packet, SemanticPointer, SemanticRay, SemanticScene, SeqPacket,
};
use xr_protocols::{CAPABILITIES, Role, message_capability};
use xr_spatial_kit::Theme;

#[path = "placement.rs"]
mod placement;

/// Identity under a scroll gesture, including embedded Wayland surfaces.
#[derive(PartialEq, Eq)]
pub enum ScrollTarget {
    Surface(String),
    Panel(u64, String),
}

/// A fingertip must approach, touch and withdraw from the same visible button.
#[derive(Default)]
pub struct ButtonPoke {
    target: Option<(u64, String)>,
    down: bool,
}

pub const HOST_POINTER_SOURCE: &str = "host_pointer";

/// The built-in UKUI tokens are immutable. `Theme::default()` parses its JSON on
/// every call, so validation and per-frame draw preparation share one instance.
pub(crate) fn ukui_theme() -> &'static Theme {
    static THEME: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
    THEME.get_or_init(Theme::default)
}

#[derive(Clone)]
struct Root {
    logical: [f32; 2],
    size: [f32; 2],
    position: [f32; 3],
    policy: String,
    rotation: [f32; 3],
}
impl Default for Root {
    fn default() -> Self {
        Self {
            logical: [800., 500.],
            size: [0.8, 0.5],
            position: [0., 1.5, -1.5],
            policy: "world_locked".into(),
            rotation: [0.; 3],
        }
    }
}
// A snapshot ID is unique for the lifetime of its window-server connection.
// The window server issues decimal IDs across all surfaces. Queue replacement
// may leave gaps and different surfaces can reach the Shell out of order.
#[derive(Default)]
struct UsedSnapshotIds {
    ranges: BTreeMap<u64, u64>,
    other: BTreeSet<String>,
}

impl UsedSnapshotIds {
    fn insert(&mut self, id: &str) -> bool {
        // Preserve the wire identity of noncanonical spellings such as "01".
        if (id == "0" || matches!(id.as_bytes().first(), Some(b'1'..=b'9')))
            && let Ok(value) = id.parse::<u64>()
        {
            let start = match self.ranges.range(..=value).next_back() {
                Some((_, &end)) if value <= end => return false,
                Some((&start, &end)) if value - end == 1 => start,
                _ => value,
            };
            let end = value
                .checked_add(1)
                .and_then(|next| self.ranges.remove(&next))
                .unwrap_or(value);
            self.ranges.insert(start, end);
            true
        } else {
            self.other.insert(id.to_owned())
        }
    }
}

struct Peer {
    socket: Option<SeqPacket>,
    id: u64,
    generation: String,
    endpoint: String,
    role: Option<Role>,
    capabilities: Vec<String>,
    revision: u64,
    widget_surfaces: BTreeMap<xr_component_ipc::WidgetId, cognitive_widgets::WidgetSurface>,
    nodes: BTreeMap<String, Node>,
    spawn_frames: BTreeMap<String, hyperspace_scene::spatial::Frame>,
    root: Root,
    used_buffers: UsedSnapshotIds,
}
fn accepts_event(capabilities: &[String], kind: &str) -> bool {
    let required = message_capability(kind);
    required == "core.v1" || capabilities.iter().any(|cap| cap == required)
}
impl Peer {
    fn socket(&self) -> Result<&SeqPacket> {
        self.socket
            .as_ref()
            .context("protected panel has no public component socket")
    }
    // Replies retain their request ID, including handshake and capability errors.
    fn envelope(&self, session: &str, kind: &str, request: &str, payload: Value) -> Value {
        json!({"type":kind,"request_id":request,"session_generation":session,"component_id":self.id.to_string(),"component_generation":self.generation,"payload":payload})
    }
    fn send(&self, session: &str, kind: &str, request: &str, payload: Value) -> Result<()> {
        let packet = self.envelope(session, kind, request, payload);
        if self.role == Some(Role::CognitiveAgent) || matches!(kind, "AetherThemeChanged" | "AetherColorScheme") {
            self.socket()?.send_nowait(&packet)
        } else {
            self.socket()?.send(&packet, &[])
        }
    }
    // A client can exit on Back between the IPC poll and the last ray
    // sample. Retire it in tick(), where captures, focus and routes are
    // released together. Never send the same click or Back to another target.
    fn deliver_ui(result: Result<()>) -> Result<bool> {
        use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected};
        match result {
            Err(e)
                if e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(
                        io.kind(),
                        ConnectionReset | BrokenPipe | ConnectionAborted | NotConnected
                    )
                }) =>
            {
                Ok(false)
            }
            other => other.map(|()| true),
        }
    }
    fn send_event(&self, session: &str, kind: &str, payload: Value) -> Result<bool> {
        if !accepts_event(&self.capabilities, kind) {
            return Ok(false);
        }
        let sent = self.send(session, kind, "0", payload);
        if kind == "InputEvent" {
            return Self::deliver_ui(sent);
        }
        sent.map(|()| true)
    }
    fn error(&self, session: &str, request: &str, code: &str, message: &str) -> Result<()> {
        self.send(
            session,
            "Error",
            request,
            json!({"code":code,"message":message}),
        )
    }
}
#[derive(Clone)]
struct Window {
    owner: u64,
    state: Value,
    width: u32,
    height: u32,
    pixels: Arc<PanelPixels>,
    position: [f32; 3],
    rotation: [f32; 3],
    placed: bool,
    size: [f32; 2],
    frame: u64,
    last_submission: u64,
    opaque: bool,
    minimized: bool,
    curved: bool,
}
impl Window {
    fn update_protocol_state(&mut self, state: Value) -> bool {
        // Serial-only WindowState messages still advance subscribers' snapshots.
        // The submitted pixels arrive separately in ShmBufferCommit.
        if let Some(serial) = state.get("commit_serial") {
            self.state["commit_serial"] = serial.clone();
        }
        let layout_changed = self.state != state;
        self.state = state;
        layout_changed
    }

    fn windowless_files(&self) -> bool {
        self.state["app_id"] == "org.openkylin.XRFiles"
            && self.state["role"] == "toplevel"
            && self.state["parent_surface_id"].is_null()
    }

    fn parent_key(&self) -> Option<String> {
        let id = self.state["parent_surface_id"].as_str()?;
        let generation = self.state["window_server_generation"].as_str()?;
        Some(format!("{generation}:{id}"))
    }

    fn is_dialog(&self) -> bool {
        self.state["parent_surface_id"].is_string()
            && (self.state["role"] == "toplevel"
                || (self.state["role"] == "xwayland"
                    && self.state["x11_override_redirect"] == false))
    }

    fn has_window_controls(&self) -> bool {
        if !self.state["parent_surface_id"].is_null() {
            return false;
        }
        match self.state["role"].as_str() {
            None | Some("toplevel") => true,
            Some("xwayland") => self.state["window_controls"] == true,
            _ => false,
        }
    }
}
#[derive(Clone)]
enum Target {
    Orbit(bool),
    Node(u64, String),
    Window(String),
    Close(String),
    Move(String),
    Resize(String, bool),
    Orb(String),
    Minimize(String),
    Curve(String),
}
impl Target {
    fn companion_key(&self) -> Option<&str> {
        match self {
            Self::Close(key)
            | Self::Move(key)
            | Self::Resize(key, _)
            | Self::Orb(key)
            | Self::Minimize(key)
            | Self::Curve(key) => Some(key),
            _ => None,
        }
    }
}
#[derive(Clone)]
struct Grab {
    distance: f32,
    local_anchor: [f32; 3],
    point: [f32; 3],
}
#[derive(Clone)]
struct Bimanual {
    span: f32,
    logical: [f32; 2],
    size: [f32; 2],
    anchor: [f32; 3],
}
#[derive(Clone)]
struct Capture {
    button: u32,
    button_sent: bool,
    click: Option<SurfacePress>,
    target: Target,
    /// Real application surface bound at press, even when a UI node embeds it.
    surface: Option<String>,
    resize_frame: Option<hyperspace_scene::spatial::Frame>,
    resize_rotation: [f32; 3],
    grab: Option<Grab>,
    size: [f32; 2],
    logical: [f32; 2],
    id: String,
    interaction: String,
    start: [f32; 2],
    position: [f32; 3],
}
struct PreviousPlacement {
    position: [f32; 3],
    rotation: [f32; 3],
    placed: bool,
    motion: Option<crate::motion::WindowMotion>,
}

struct SpatialUndo {
    placements: BTreeMap<String, PreviousPlacement>,
    geometry: BTreeMap<String, [f32; 2]>,
    theme: Option<AetherTheme>,
}

#[derive(Default)]
struct SpatialUndoStack(Vec<SpatialUndo>);

impl SpatialUndoStack {
    fn forget_surface(&mut self, key: &str) {
        self.0
            .retain(|transaction| !transaction.placements.contains_key(key));
    }
}

const IMMERSIVE_MENU: u64 = u64::MAX;

pub struct Desktop {
    pub density: hyperspace_scene::backend::DesktopDensity,
    opaque_session: Option<u64>,
    immersive_overlay: bool,
    immersive_controls: bool,
    pub exit_session: Option<u64>,
    trusted_snapshot: Option<trusted_gate::Pending>,
    last_seat_notice: Option<Instant>,
    synapse_channel: Option<SeqPacket>,
    synapse_prompt: Option<trusted_gate::SynapsePrompt>,
    trusted_controller_seat: bool,
    dmabuf_feedback: Option<DmabufFeedback>,
    dmabuf_imports: Vec<(String, DmabufImage)>,
    dmabuf_updates: Vec<(String, Option<DmabufFrame>)>,
    external_windows: BTreeMap<String, u32>,
    listener: SeqPacket,
    active_peer: Option<(u64, String, Value, Vec<String>)>,
    outbox: RefCell<Vec<(u64, String, Value)>>,
    pending_requests: BTreeMap<(u64, String), String>,
    path: PathBuf,
    inode: u64,
    session: String,
    next_peer: u64,
    peers: BTreeMap<u64, Peer>,
    windows: BTreeMap<String, Window>,
    moves: BTreeMap<String, crate::motion::WindowMotion>,
    undo: SpatialUndoStack,
    aether_theme: Option<AetherTheme>,
    shell_theme: Arc<Theme>,
    palette_revision: u64,
    aether_revision: u64,
    palette_pending: bool,
    scan_controls_appearance: bool,
    settled_scheme: Option<xr_component_ipc::AetherColorScheme>,
    dim_passthrough: bool,
    aether_restore_serial: u64,
    device_profile: Option<Value>,
    aether_presets: Vec<AetherPreset>,
    aether_generated: bool,
    semantic_subscribers: BTreeSet<u64>,
    semantic_rays: BTreeMap<SemanticPointer, SemanticRay>,
    last_aim: [Option<([f32; 3], [f32; 3])>; 3],
    semantic_sent: Option<(Instant, SemanticScene)>,
    semantic_dirty: bool,
    view_bounds: Option<[f32; 2]>,
    orbit: Option<orbit::Orbit>,
    placement_changed: bool,
    revision: u64,
    applet_input: Option<u64>,
    focus_epoch: u64,
    pending_focus_acks: VecDeque<(u64, Option<String>)>,
    focus: Option<String>,
    focus_applied: bool,
    workspace: u32,
    system: Value,
    system_owner: u64,
    clipboard_owner: u64,
    clipboard: Value,
    captures: BTreeMap<String, Capture>,
    hovers: BTreeMap<String, (u64, String)>,
    bimanual: BTreeMap<String, Bimanual>,
    event: u64,
    debug: bool,
    dirty: bool,
    prepared_panels: Vec<Panel>,
    native_window_panels: BTreeMap<String, usize>,
    pending_damage: BTreeMap<String, Vec<[u32; 4]>>,
    panel_pixels_changed: bool,
    state_dirty: bool,
    pending_pointer: Option<Value>,
    pending_scroll: Option<Value>,
    surface_feedback_source: Option<(String, String, Instant)>,
    application_feedback: BTreeMap<String, (Instant, f32, i64)>,
    last_clicks: BTreeMap<String, SurfaceClick>,
    last_page: BTreeMap<String, Instant>,
    pointer_ray: Option<[f32; 3]>,
    host_pointer_visible: bool,
    navigation: navigation::Navigation,
    host_keys: BTreeSet<u32>,
    pub focused: bool,
    pub controller_visuals: u8,
    pub single_window_trial: bool,
    direct_shell_panels: bool,
    cache_applet_panels: bool,
    pub spatial_fast_path: bool,
    taskbar_follow: crate::taskbar_follow::TaskbarFollow,
    ui_offset: [f32; 3],
    ui_anchor_ready: bool,
    horizon_head: Option<([f32; 3], [f32; 4])>,
    cognitive_wrists: [Option<[f32; 3]>; 2],
    cognitive_avatar: Option<xr_agent_avatar::Presentation>,
    cognitive_gaze: Option<[f32; 3]>,
    lifts: BTreeMap<(u64, String), f32>,
    expanded_orbs: BTreeMap<String, String>,
    companion_hovers: BTreeMap<String, String>,
    companion_lifts: BTreeMap<String, f32>,
    agent_skin: xr_agent_avatar::Skin,
    fullscreen_convergence: bool,
    snapshot_access: bool,
    snapshot_events: VecDeque<(u64, &'static str)>,
    snapshot_event_sequence: u64,
    agent_presence: Option<(u64, xr_agent_avatar::Presence, Option<String>)>,
    shell_cache: BTreeMap<String, spatial_ui::ShellRaster>,
    raster_cache: BTreeMap<String, VecDeque<(Value, Arc<PanelPixels>)>>,
    stats: Value,
}
fn number(v: &Value, k: &str) -> Result<u64> {
    v[k].as_str()
        .context(format!("{k} must be a decimal string"))?
        .parse()
        .map_err(Into::into)
}
fn key(v: &Value) -> Result<String> {
    Ok(format!(
        "{}:{}",
        v["window_server_generation"]
            .as_str()
            .context("window generation missing")?,
        v["surface_id"].as_str().context("surface missing")?
    ))
}
fn vector<const N: usize>(v: &Value) -> Result<[f32; N]> {
    let a = v.as_array().context("expected vector")?;
    ensure!(a.len() == N, "wrong vector length");
    let mut out = [0.; N];
    for i in 0..N {
        out[i] = a[i].as_f64().context("expected finite number")? as f32;
        ensure!(out[i].is_finite(), "non-finite vector");
    }
    Ok(out)
}
fn node_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
fn monotonic() -> u64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}
impl Desktop {
    pub fn publish_device_profile(&mut self, profile: Value) {
        self.broadcast("DeviceCapabilityProfile", profile.clone());
        self.device_profile = Some(profile);
    }

    pub fn set_dmabuf_feedback(&mut self, feedback: Option<DmabufFeedback>) {
        self.dmabuf_feedback = feedback;
    }
    pub fn take_dmabuf_imports(&mut self) -> Vec<(String, DmabufImage)> {
        std::mem::take(&mut self.dmabuf_imports)
    }
    pub fn requeue_dmabufs(&mut self, frames: Vec<(String, DmabufFrame)>) {
        self.dmabuf_updates.splice(
            ..0,
            frames.into_iter().map(|(key, frame)| (key, Some(frame))),
        );
    }
    pub fn take_dmabuf_updates(&mut self) -> Vec<(String, Option<DmabufFrame>)> {
        std::mem::take(&mut self.dmabuf_updates)
    }
    pub fn dmabuf_import_result(
        &mut self,
        id: &str,
        result: std::result::Result<(), String>,
    ) -> Result<()> {
        let (owner, import_id) = id.split_once(':').context("invalid import ticket")?;
        if let Some(peer) = self.peers.get(&owner.parse::<u64>()?) {
            peer.send(
                &self.session,
                "DmabufImportResult",
                "0",
                json!({"import_id":import_id,"success":result.is_ok(),"message":result.err()}),
            )?;
        }
        Ok(())
    }
    fn refresh_window_panel(&mut self, key: &str, size_changed: bool) {
        if size_changed { self.clear_window_overlap(key); }
        // A native-size window with no dependent preview can replace its raster
        // without rebuilding peer nodes or recomputing spatial geometry.
        let window = &self.windows[key];
        if !self.dirty && !size_changed {
            if let Some(panel) = self
                .native_window_panels
                .get(key)
                .map(|&index| &mut self.prepared_panels[index])
                .filter(|p| (p.width, p.height) == (window.width, window.height))
            {
                panel.bgra = window.pixels.clone();
                panel.damage = None;
                self.panel_pixels_changed = true;
                return;
            }
        }
        self.dirty = true;
    }

    pub fn new(path: &Path, debug: bool) -> Result<Self> {
        let dir = path.parent().context("component socket needs parent")?;
        if !dir.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let meta = fs::symlink_metadata(dir)?;
        ensure!(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "component directory must be owned by caller and mode0700"
        );
        let listener = SeqPacket::listen(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let inode = fs::metadata(path)?.ino();
        let session = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
            .to_string();
        println!(
            "XR_COMPONENT_SOCKET={} GENERATION={session}",
            path.display()
        );
        Ok(Self {
            density: Default::default(),
            trusted_snapshot: None,
            last_seat_notice: None,
            synapse_channel: trusted_gate::inherited_synapse_channel()?,
            synapse_prompt: None,
            trusted_controller_seat: false,
            dmabuf_feedback: None,
            dmabuf_imports: Vec::new(),
            dmabuf_updates: Vec::new(),
            external_windows: BTreeMap::new(),
            listener,
            active_peer: None,
            outbox: RefCell::new(Vec::new()),
            pending_requests: BTreeMap::new(),
            path: path.into(),
            inode,
            session,
            next_peer: 1,
            peers: BTreeMap::new(),
            windows: BTreeMap::new(),
            moves: BTreeMap::new(),
            undo: SpatialUndoStack::default(),
            aether_theme: None,
            shell_theme: Arc::new(Theme::default()),
            palette_revision: 0,
            aether_revision: 0,
            palette_pending: false,
            scan_controls_appearance: false,
            settled_scheme: None,
            dim_passthrough: false,
            aether_restore_serial: 0,
            device_profile: None,
            aether_presets: Vec::new(),
            aether_generated: false,
            semantic_subscribers: BTreeSet::new(),
            semantic_rays: BTreeMap::new(),
            last_aim: [None; 3],
            semantic_sent: None,
            semantic_dirty: false,
            view_bounds: None,
            orbit: None,
            placement_changed: false,
            revision: 0,
            applet_input: None,
            focus_epoch: 0,
            pending_focus_acks: VecDeque::new(),
            focus: None,
            focus_applied: false,
            workspace: 0,
            system: json!({}),
            system_owner: 0,
            clipboard_owner: 0,
            clipboard: Value::Null,
            captures: BTreeMap::new(),
            hovers: BTreeMap::new(),
            bimanual: BTreeMap::new(),
            event: 0,
            controller_visuals: 3,
            single_window_trial: false,
            direct_shell_panels: false,
            cache_applet_panels: false,
            spatial_fast_path: true,
            debug,
            dirty: true,
            prepared_panels: Vec::new(),
            native_window_panels: BTreeMap::new(),
            pending_damage: BTreeMap::new(),
            panel_pixels_changed: false,
            state_dirty: false,
            pending_pointer: None,
            pending_scroll: None,
            surface_feedback_source: None,
            application_feedback: BTreeMap::new(),
            last_clicks: BTreeMap::new(),
            last_page: BTreeMap::new(),
            pointer_ray: None,
            host_pointer_visible: false,
            navigation: Default::default(),
            host_keys: BTreeSet::new(),
            opaque_session: None,
            immersive_overlay: false,
            immersive_controls: false,
            exit_session: None,
            focused: false,
            taskbar_follow: Default::default(),
            ui_offset: [0.; 3],
            ui_anchor_ready: true,
            horizon_head: None,
            cognitive_wrists: [None; 2],
            cognitive_avatar: None,
            cognitive_gaze: None,
            lifts: BTreeMap::new(),
            expanded_orbs: BTreeMap::new(),
            companion_hovers: BTreeMap::new(),
            companion_lifts: BTreeMap::new(),
            agent_skin: xr_agent_avatar::Skin::default(),
            fullscreen_convergence: true,
            snapshot_access: true,
            snapshot_events: VecDeque::new(),
            snapshot_event_sequence: 0,
            agent_presence: None,
            shell_cache: BTreeMap::new(),
            raster_cache: BTreeMap::new(),
            stats: json!({"connections":0,"disconnects":0,"scene_transactions":0,"shm_commits":0,"buffer_releases":0,"input_events":0,"cancellations":0,"protocol_errors":0,"focus_changes":0}),
        })
    }
    fn count(&mut self, k: &str) {
        self.stats[k] = json!(self.stats[k].as_u64().unwrap_or(0) + 1);
    }
    fn changed(&mut self) {
        self.state_dirty = true;
        self.dirty = true;
        self.semantic_dirty = true;
    }
    pub fn summary(&self) -> Value {
        json!({"stats":self.stats,"state_revision":self.revision.to_string(),"window_count":self.windows.len(),"component_count":self.peers.len(),"workspace":self.workspace,"focus_epoch":self.focus_epoch.to_string(),"focus_applied":self.focus_applied,"capture_active":!self.captures.is_empty(),"capture_count":self.captures.len()})
    }
    pub fn snapshot(&self) -> Value {
        let windows: Vec<_> = self
            .windows
            .iter()
            .map(|(k, w)| {
                let mut v = w.state.clone();
                for field in ["title", "app_id"] {
                    if let Some(text) = v[field].as_str() {
                        v[field] = json!(text.chars().take(256).collect::<String>());
                    }
                }
                v["minimized"] = json!(w.minimized);
                v["curved"] = json!(w.curved);
                v["focused"] = json!(self.focus.as_ref() == Some(k));
                v["position_m"] = json!(w.position);
                v["dmabuf_fourcc"] = json!(self.external_windows.get(k));
                v["rotation_degrees"] = json!(w.rotation);
                v["size_m"] = json!(w.size);
                if w.state["parent_surface_id"].is_string()
                    && let Some(frame) = self.window_frame(k, 0)
                {
                    v["position_m"] = json!(frame.position);
                    v["size_m"] = json!(frame.size);
                    v["curved"] = json!(frame.curve > 0.);
                }
                v["last_frame_id"] = json!(w.frame.to_string());
                v
            })
            .collect();
        let mut components:Vec<_>=self.peers.values().filter(|p|p.role.is_some()).map(|p|json!({"component_id":p.id.to_string(),"component_generation":p.generation,"endpoint":p.endpoint,"role":p.role.map(Role::name),"scene_revision":p.revision.to_string(),"node_count":p.nodes.len(),"root":{"logical_size":p.root.logical,"size_m":p.root.size,"position_m":self.root_frame(p).position,"policy":p.root.policy}})).collect();
        if let Some((_, role, component, _)) = &self.active_peer {
            if !role.is_empty() {
                components.push(component.clone());
            }
        }
        json!({"opaque_session":self.opaque_session,"system_overlay":self.overlay_session().is_some(),"spatial_fast_path":self.spatial_fast_path,"controller_visuals":self.controller_visuals,"state_revision":self.revision.to_string(),"windows":windows,"components":components,"active_workspace":self.workspace,"focus_epoch":self.focus_epoch.to_string(),"focus":self.focus,"focus_applied":self.focus_applied,"system":self.system,"clipboard":self.clipboard_summary(),"stats":self.stats,"taskbar_mode":self.taskbar_follow.mode(),"taskbar_follow":self.taskbar_follow,"taskbar_capture_frozen":self.taskbar_captured(),"pointer_captures":self.captures.keys().collect::<Vec<_>>(),"pointer_hovers":self.hovers})
    }
    fn clipboard_summary(&self) -> Value {
        if self.clipboard.is_null() {
            return Value::Null;
        }
        let text = self.clipboard["text"].as_str().unwrap_or("");
        json!({"mime_type":self.clipboard["mime_type"],"preview":text.chars().take(128).collect::<String>(),"bytes":text.len()})
    }
    fn forward_request(
        &mut self,
        origin: u64,
        request: &str,
        kind: &str,
        mut payload: Value,
    ) -> Result<()> {
        ensure!(self.pending_requests.len() < 256, "pending request limit");
        payload["origin_component_id"] = json!(origin.to_string());
        payload["origin_request_id"] = json!(request);
        self.to_endpoint("surface_provider", kind, payload)?;
        self.pending_requests.insert(
            (origin, request.into()),
            if kind == "SurfaceInput" {
                "InputAccepted".into()
            } else {
                "IntentAccepted".into()
            },
        );
        Ok(())
    }
    fn surface_input_for(&mut self, origin: u64, request: &str, mut payload: Value) -> Result<()> {
        ensure!(
            self.focus_applied,
            "stale_focus_epoch: focus not acknowledged"
        );
        let k = self.focus.as_ref().context("no focused surface")?;
        let w = &self.windows[k];
        payload["focus_epoch"] = json!(self.focus_epoch.to_string());
        payload["surface_id"] = w.state["surface_id"].clone();
        payload["window_server_generation"] = w.state["window_server_generation"].clone();
        self.forward_request(origin, request, "SurfaceInput", payload)
    }
    fn broadcast(&self, kind: &str, payload: Value) {
        if let Some((id, role, _, capabilities)) = &self.active_peer {
            if !role.is_empty() && accepts_event(capabilities, kind) {
                self.outbox
                    .borrow_mut()
                    .push((*id, kind.into(), payload.clone()));
            }
        }
        for p in self
            .peers
            .values()
            .filter(|p| p.role.is_some() && p.socket.is_some())
        {
            let _ = p.send_event(&self.session, kind, payload.clone());
        }
    }
    fn to_endpoint(&self, role: &str, kind: &str, payload: Value) -> Result<()> {
        let mut found = false;
        let mut delivered = false;
        for p in self.peers.values().filter(|p| p.endpoint == role) {
            found = true;
            delivered |= p.send_event(&self.session, kind, payload.clone())?;
        }
        if let Some((id, active_role, _, capabilities)) = &self.active_peer {
            if role == active_role {
                found = true;
                if accepts_event(capabilities, kind) {
                    self.outbox.borrow_mut().push((*id, kind.into(), payload));
                    delivered = true;
                }
            }
        }
        ensure!(found, "{role} service unavailable");
        ensure!(
            delivered,
            "missing_capability: {role} has no receiver for {}",
            message_capability(kind)
        );
        Ok(())
    }
    pub fn tick(&mut self) -> Result<()> {
        self.expire_trusted_snapshot()?;
        self.poll_synapse_gate();
        while let Some(socket) = self.listener.accept()? {
            let id = self.next_peer;
            self.next_peer += 1;
            self.peers.insert(
                id,
                Peer {
                    socket: Some(socket),
                    id,
                    generation: id.to_string(),
                    endpoint: String::new(),
                    role: None,
                    capabilities: Vec::new(),
                    revision: 0,
                    widget_surfaces: BTreeMap::new(),
                    nodes: BTreeMap::new(),
                    spawn_frames: BTreeMap::new(),
                    root: Root::default(),
                    used_buffers: UsedSnapshotIds::default(),
                },
            );
            self.count("connections");
        }

        let ids: Vec<_> = self.peers.values().filter(|p| p.socket.is_some()).map(|p| p.id).collect();
        for id in ids {
            let Some(mut peer) = self.peers.remove(&id) else {
                continue;
            };
            self.refresh_cognitive_surfaces(&mut peer, Instant::now());
            let mut live = true;
            for _ in 0..32 {
                match peer.socket()?.recv(0) {
                    Ok(Some(packet)) => {
                        let request = packet.message["request_id"]
                            .as_str()
                            .unwrap_or("0")
                            .to_owned();
                        let transaction = packet.message["type"] == "SceneTransaction";
                        self.active_peer = Some((
                            peer.id,
                            peer.endpoint.clone(),
                            json!({"component_id":peer.id.to_string(),"component_generation":peer.generation,"endpoint":peer.endpoint,"role":peer.role.map(Role::name),"scene_revision":peer.revision.to_string(),"node_count":peer.nodes.len(),"root":{"logical_size":peer.root.logical,"size_m":peer.root.size,"position_m":self.root_frame(&peer).position,"policy":peer.root.policy}}),
                            peer.capabilities.clone(),
                        ));
                        let handled = self.handle(&mut peer, packet);
                        self.active_peer = None;
                        let queued = std::mem::take(&mut *self.outbox.borrow_mut());
                        for (target, kind, payload) in queued {
                            if target == peer.id {
                                if peer.send_event(&self.session, &kind, payload).is_err() {
                                    live = false;
                                }
                            }
                        }
                        if let Err(error) = handled {
                            self.count("protocol_errors");
                            eprintln!("XR_PROTOCOL_ERROR peer={id} {error:#}");
                            let description = error.to_string();
                            let code = [
                                "unsupported_version",
                                "missing_capability",
                                "stale_generation",
                                "stale_revision",
                                "wrong_role",
                                "limit_exceeded",
                                "unknown_surface",
                                "stale_focus_epoch",
                                "invalid_buffer",
                            ]
                            .into_iter()
                            .find(|c| description.contains(c))
                            .unwrap_or("invalid_message");
                            let response = if transaction {
                                peer.send(&self.session,"SceneRejected",&request,json!({"code":code,"revision":peer.revision.to_string(),"message":description}))
                            } else {
                                peer.error(&self.session, &request, code, &description)
                            };
                            if response.is_err() {
                                live = false;
                                break;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        live = false;
                        break;
                    }
                }
            }
            if live {
                self.peers.insert(id, peer);
            } else {
                self.disconnect(&peer)?;
            }
        }
        if self.state_dirty {
            self.enforce_window_budget();
            self.state_dirty = false;
            self.revision += 1;
            self.broadcast("StateChanged", self.snapshot());
        }
        self.publish_semantic_scene()?;
        Ok(())
    }
    fn end_applet_input(&mut self) -> Result<()> {
        if self.applet_input.take().is_some() && self.peers.values().any(|p| p.endpoint == "system_ui") {
            self.to_endpoint("system_ui", "ComponentCommand", json!({"panel":"keyboard","intent":"hide"}))?;
        }
        Ok(())
    }
    fn disconnect(&mut self, p: &Peer) -> Result<()> {
        self.navigation.remove(p.id);
        if self.applet_input == Some(p.id) { self.end_applet_input()?; }
        if p.endpoint == "system_ui" { self.applet_input = None; }
        self.cancel_trusted_snapshot_if_owned(p.id);
        self.count("disconnects");
        if self
            .agent_presence
            .as_ref()
            .is_some_and(|state| state.0 == p.id)
        {
            self.agent_presence = None;
        }
        self.semantic_subscribers.remove(&p.id);
        if self.semantic_subscribers.is_empty() {
            self.semantic_sent = None;
            self.semantic_rays.clear();
        }
        if self.system_owner == p.id {
            self.system = json!({});
            self.system_owner = 0;
        }
        if self.clipboard_owner == p.id {
            self.clipboard = Value::Null;
            self.clipboard_owner = 0;
        }
        if p.role == Some(Role::SurfaceProvider) {
            self.host_keys.clear();
            self.pending_focus_acks.clear();
            let pending = std::mem::take(&mut self.pending_requests);
            for ((origin, request), _) in pending {
                if let Some(client) = self.peers.get(&origin) {
                    let _ = client.error(
                        &self.session,
                        &request,
                        "service_unavailable",
                        "window service disconnected",
                    );
                }
            }
        }
        self.pending_requests
            .retain(|(origin, _), _| *origin != p.id);
        self.cancel_if(
            |t| {
                matches!(t,Target::Node(id,_) if *id==p.id)
                    || t.companion_key()
                        .and_then(Self::panel_key)
                        .is_some_and(|(id, _)| id == p.id)
            },
            "peer disconnected",
        );
        let removed: Vec<_> = self
            .windows
            .iter()
            .filter(|(_, w)| w.owner == p.id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in removed {
            self.remove_window(&k)?;
        }
        self.changed();
        println!("XR_COMPONENT_DISCONNECT id={} role={:?}", p.id, p.role);
        Ok(())
    }
    fn handle(&mut self, p: &mut Peer, packet: Packet) -> Result<()> {
        let v = packet.message;
        let kind = v["type"].as_str().context("missing message type")?;
        let request = v["request_id"]
            .as_str()
            .context("request_id must be string")?;
        let payload = &v["payload"];
        if p.role.is_none() {
            ensure!(
                kind == "Hello" && packet.fds.is_empty(),
                "first packet must be Hello without FDs"
            );
            if payload["protocol_major"] != 2 {
                p.error(
                    &self.session,
                    request,
                    "unsupported_version",
                    "major must be 2",
                )?;
                bail!("unsupported_version");
            }
            let role = payload["role"]
                .as_str()
                .and_then(Role::parse)
                .context("wrong_role")?;
            let endpoint = payload["endpoint"].as_str().context("missing endpoint")?;
            ensure!(endpoint != Role::ProtectedPanelShell.name(), "wrong_role");
            ensure!(
                !endpoint.is_empty() && endpoint.len() <= 128,
                "invalid endpoint"
            );
            ensure!(
                (endpoint == "surface_provider") == (role == Role::SurfaceProvider),
                "wrong_role"
            );
            ensure!(
                !self.peers.values().any(|other| other.endpoint == endpoint),
                "endpoint already connected"
            );
            let supported: Vec<String> = CAPABILITIES
                .iter()
                .map(|s| s.to_string())
                .chain(self.debug.then_some("debug.v1".into()))
                .filter(|cap: &String| {
                    role.offers(cap)
                        && (cap != "dmabuf.syncobj.v1"
                            || (role == Role::SurfaceProvider && self.dmabuf_feedback.is_some()))
                })
                .collect();
            let required = payload["required_capabilities"]
                .as_array()
                .context("missing required capabilities")?;
            ensure!(
                required
                    .iter()
                    .all(|c| c.as_str().is_some_and(|s| supported.iter().any(|x| x == s))),
                "missing_capability"
            );
            ensure!(
                required.iter().any(|c| c == "core.v1"),
                "missing_capability: core.v1 required"
            );
            let optional = payload["optional_capabilities"]
                .as_array()
                .context("missing optional capabilities")?;
            p.role = Some(role);
            p.endpoint = endpoint.into();
            p.capabilities = supported
                .into_iter()
                .filter(|cap| {
                    required
                        .iter()
                        .chain(optional.iter())
                        .any(|v| v.as_str() == Some(cap.as_str()))
                })
                .collect();
            let mut root = Root::default();
            if role == Role::ShellChrome && endpoint == "dock" {
                root.position = [0., 1.05, -1.5];
            } else if role == Role::ShellChrome && endpoint == "system_ui" {
                root.position = [0.9, 1.6, -1.8];
            }
            p.root = root;
            p.send(&self.session,"Welcome",request,json!({"protocol_major":2,"protocol_minor":0,"capabilities":p.capabilities,"session_generation":self.session,"component_id":p.id.to_string(),"component_generation":p.generation,"root_id":"root","scene_revision":"0","device_capability_profile":self.device_profile,"aether_selection_geometry":self.direct_shell_panels,"host_keyboard_pointer":self.navigation.host_keyboard_pointer,"default_window_size":self.density.window_size(),"dmabuf_feedback":self.dmabuf_feedback,"limits":{"metadata_bytes":65536,"nodes_per_component":512,"transaction_operations":128,"shm_max_dimension_px":8192,"shm_max_bytes":134217728}}))?;
            println!("XR_COMPONENT_CONNECTED id={} role={:?}", p.id, p.role);
            self.changed();
            return Ok(());
        }
        ensure!(
            v["session_generation"] == self.session
                && v["component_id"] == p.id.to_string()
                && v["component_generation"] == p.generation,
            "stale_generation: connection identity changed"
        );
        ensure!(
            matches!(
                kind,
                "ShmBufferCommit" | "DmabufImport" | "DmabufBufferCommit"
            ) || packet.fds.is_empty(),
            "non-shm message carries FDs"
        );
        let capability = message_capability(kind);
        ensure!(
            p.capabilities.iter().any(|c| c == capability),
            "missing_capability: {capability}"
        );
        match kind {
            "TrustedSnapshotRequest" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                self.request_trusted_snapshot(
                    p,
                    request,
                    serde_json::from_value(payload.clone())?,
                )?;
            }
            "TrustedSnapshotCollect" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                self.collect_trusted_snapshot(
                    p,
                    request,
                    serde_json::from_value(payload.clone())?,
                )?;
            }
            "CognitiveWidgetSurface" | "CognitiveWidgetDelta" | "CognitiveGhost" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                if kind == "CognitiveWidgetSurface" {
                    self.upsert_cognitive_surface(p, serde_json::from_value(payload.clone())?)?;
                } else if kind == "CognitiveWidgetDelta" {
                    self.patch_cognitive_surface(p, serde_json::from_value(payload.clone())?)?;
                } else {
                    self.show_cognitive_ghost(p, serde_json::from_value(payload.clone())?)?;
                }
                p.send(&self.session, "CognitiveWidgetApplied", request, json!({}))?;
            }
            "GetCognitiveView" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                ensure!(payload == &json!({}), "view query takes no parameters");
                p.send(
                    &self.session,
                    "CognitiveView",
                    request,
                    json!(self.cognitive_fov()),
                )?;
            }
            "SubscribeSemanticScene" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                ensure!(payload == &json!({}), "subscription takes no parameters");
                self.refresh_initial_aim();
                let scene = self.semantic_scene();
                p.send(&self.session, "SemanticScene", request, json!(&scene))?;
                if self.semantic_subscribers.is_empty() {
                    self.semantic_sent = Some((Instant::now(), scene));
                    self.semantic_dirty = false;
                }
                self.semantic_subscribers.insert(p.id);
            }
            "CognitiveTransaction" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                let transaction: CognitiveTransaction = serde_json::from_value(payload.clone())?;
                let placed_windows = !transaction.placements.is_empty();
                self.apply_cognitive_transaction(transaction)?;
                if placed_windows {
                    self.clear_cognitive_ghosts(p);
                }
                p.send(&self.session, "CognitiveApplied", request, json!({}))?;
            }
            "SpatialUndo" => {
                ensure!(
                    matches!(p.role, Some(Role::CognitiveAgent | Role::ShellChrome)),
                    "wrong_role"
                );
                ensure!(payload == &json!({}), "undo takes no parameters");
                self.undo_layout()?;
                p.send(&self.session, "CognitiveApplied", request, json!({}))?;
            }
            "GetAetherTheme" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                p.send(
                    &self.session,
                    "AetherTheme",
                    request,
                    json!(&self.aether_theme),
                )?;
                p.send_event(&self.session, "AetherColorScheme", json!(self.settled_scheme))?;
            }
            "GetAetherPresets" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                p.send(
                    &self.session,
                    "AetherPresets",
                    request,
                    json!(&self.aether_presets),
                )?;
            }
            "SetAetherPreset" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                self.apply_cognitive_transaction(CognitiveTransaction {
                    placements: Vec::new(),
                    theme: Some(AetherTheme::Official {
                        id: serde_json::from_value(payload.clone())?,
                    }),
                })?;
                p.send(
                    &self.session,
                    "AetherTheme",
                    request,
                    json!(&self.aether_theme),
                )?;
            }
            "GetTopology" => p.send(
                &self.session,
                "Topology",
                request,
                json!({
                    "window_count": self.windows.len(),
                    "workspace": self.workspace,
                    "focus_epoch": self.focus_epoch.to_string(),
                    "scene_revision": self.revision.to_string(),
                }),
            )?,
            "GetSnapshot" => {
                let mut snapshot = self.snapshot();
                if payload.get("widget_outline") == Some(&Value::Bool(true)) {
                    ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                    snapshot["widget_outline"] = Value::Array(self.peers.values()
                        .flat_map(|peer| peer.widget_surfaces.values())
                        .map(cognitive_widgets::WidgetSurface::outline).collect());
                }
                p.send(&self.session, "Snapshot", request, snapshot)?;
            }
            "GetLayout" => {
                ensure!(self.debug, "missing_capability: debug disabled");
                p.send(
                    &self.session,
                    "LayoutPage",
                    request,
                    self.layout(
                        payload["offset"].as_u64().unwrap_or(0) as usize,
                        payload["limit"].as_u64().unwrap_or(32) as usize,
                    ),
                )?;
            }
            "GetScene" => {
                ensure!(self.debug, "missing_capability: debug input disabled");
                let id = number(payload, "component_id")?;
                let owner = self.peers.get(&id).context("component not found")?;
                let offset = payload["offset"].as_u64().unwrap_or(0) as usize;
                let limit = payload["limit"].as_u64().unwrap_or(16).min(16) as usize;
                let nodes: Vec<_> = owner.nodes.values().skip(offset).take(limit).collect();
                p.send(&self.session,"ScenePage",request,json!({"component_id":id.to_string(),"scene_revision":owner.revision.to_string(),"offset":offset,"total":owner.nodes.len(),"nodes":nodes}))?;
            }
            "RequestResult" => {
                ensure!(p.role == Some(Role::SurfaceProvider), "wrong_role");
                let origin = number(payload, "origin_component_id")?;
                let original = payload["origin_request_id"]
                    .as_str()
                    .context("origin request missing")?
                    .to_owned();
                if let Some(kind) = self.pending_requests.remove(&(origin, original.clone())) {
                    if let Some(client) = self.peers.get(&origin) {
                        if payload["success"] == true {
                            client.send(&self.session, &kind, &original, payload.clone())?;
                        } else {
                            client.error(
                                &self.session,
                                &original,
                                "invalid_request",
                                payload["message"]
                                    .as_str()
                                    .unwrap_or("window service rejected operation"),
                            )?;
                        }
                    }
                }
            }
            "Error" => {
                eprintln!("XR_COMPONENT_REPORTED_ERROR role={:?} {}", p.role, payload);
                self.count("protocol_errors");
            }
            "SceneTransaction" => {
                ensure!(
                    matches!(p.role, Some(Role::ShellChrome | Role::SpatialApplet)),
                    "wrong_role"
                );
                let base = number(payload, "base_revision")?;
                let rev = number(payload, "revision")?;
                if base != p.revision || rev != base + 1 {
                    p.send(
                        &self.session,
                        "SceneRejected",
                        request,
                        json!({"code":"stale_revision","revision":p.revision.to_string()}),
                    )?;
                    return Ok(());
                }
                let ops = payload["operations"]
                    .as_array()
                    .context("operations missing")?;
                ensure!(ops.len() <= 128, "limit_exceeded");
                let mut nodes = p.nodes.clone();
                let mut root = p.root.clone();
                for op in ops {
                    match op["op"].as_str().context("missing operation")? {
                        "upsert_node" => {
                            let node: Node = serde_json::from_value(op.clone())?;
                            ensure!(
                                node_id(&node.node_id)
                                    && node.node_id != "root"
                                    && node_id(&node.parent_id),
                                "invalid node id"
                            );
                            ensure!(
                                [
                                    "Group",
                                    "Card",
                                    "Text",
                                    "Icon",
                                    "Button",
                                    "Slider",
                                    "SurfaceReference"
                                ]
                                .contains(&node.kind.as_str()),
                                "unknown node kind"
                            );
                            ensure!(
                                node.rect.iter().all(|n| n.is_finite() && n.abs() <= 8192.)
                                    && node.rect[2] >= 0.
                                    && node.rect[3] >= 0.
                                    && node.text.len() <= 2048
                                    && node.value.is_finite()
                                    && node.min.is_finite()
                                    && node.max.is_finite(),
                                "invalid primitive fields"
                            );
                            ensure!(
                                ukui_theme().styles.contains_key(&node.style_id)
                                    || node.style_id == "ukui.default"
                                    || (node.kind == "Group" && node.style_id.is_empty()),
                                "unregistered style id"
                            );
                            ensure!(
                                ["world_locked", "dock_lazy_follow", "head_horizon_spawn"]
                                    .contains(&node.spatial_policy.as_str())
                                    && (node.spatial_policy == "world_locked"
                                        || (node.spatial_panel
                                            && p.capabilities
                                                .iter()
                                                .any(|c| c == "scene.spatial-policy.v1"))),
                                "invalid or unnegotiated spatial policy"
                            );
                            ensure!(
                                node.spatial_policy != "head_horizon_spawn"
                                    || p.capabilities.iter().any(|c| c == "scene.horizon-spawn.v1"),
                                "unnegotiated horizon spawn"
                            );
                            ensure!(
                                node.yaw_deg.is_finite()
                                    && node.pitch_deg.is_finite()
                                    && node.yaw_deg.abs() <= 35.
                                    && (-25. ..=10.).contains(&node.pitch_deg)
                                    && node
                                        .distance_m
                                        .is_none_or(|d| d.is_finite() && (0.6..=4.).contains(&d))
                                    && ((!node.user_facing_billboard && node.distance_m.is_none())
                                        || (node.spatial_panel
                                            && node.spatial_policy == "head_horizon_spawn"
                                            && p.capabilities
                                                .iter()
                                                .any(|c| c == "scene.spherical-placement.v1"))),
                                "invalid or unnegotiated spherical placement"
                            );
                            if node.spatial_panel {
                                ensure!(
                                    node.kind == "Group"
                                        && node
                                            .logical_size
                                            .iter()
                                            .all(|v| v.is_finite() && *v >= 1. && *v <= 2048.)
                                        && node
                                            .size_m
                                            .iter()
                                            .all(|v| v.is_finite() && *v > 0. && *v <= 4.)
                                        && node
                                            .position_m
                                            .iter()
                                            .all(|v| v.is_finite() && v.abs() <= 10.)
                                        && node
                                            .rotation_degrees
                                            .iter()
                                            .all(|v| v.is_finite() && v.abs() <= 360.),
                                    "invalid spatial group geometry"
                                );
                            }
                            if node.kind == "Slider" {
                                ensure!(node.max > node.min, "invalid slider range");
                            }
                            if node.kind == "SurfaceReference" {
                                ensure!(
                                    self.windows.contains_key(&format!(
                                        "{}:{}",
                                        node.window_server_generation, node.surface_id
                                    )),
                                    "unknown_surface"
                                );
                            }
                            nodes.insert(node.node_id.clone(), node);
                        }
                        "remove_node" => {
                            let id = op["node_id"].as_str().context("node id missing")?;
                            ensure!(id != "root", "cannot remove root");
                            nodes.remove(id);
                        }
                        "set_root_policy" => {
                            root.policy =
                                op["policy"].as_str().context("root policy missing")?.into();
                            ensure!(
                                ["world_locked", "dock_lazy_follow"]
                                    .contains(&root.policy.as_str()),
                                "unknown root policy"
                            );
                            root.logical = vector(&op["logical_size"])?;
                            root.size = vector(&op["size_m"])?;
                            root.position = vector(&op["position_m"])?;
                            if op.get("rotation_degrees").is_some() {
                                root.rotation = vector(&op["rotation_degrees"])?;
                            }
                            ensure!(
                                root.logical.iter().all(|v| *v >= 1. && *v <= 2048.)
                                    && root.size.iter().all(|v| *v > 0. && *v <= 4.)
                                    && root.position.iter().all(|v| v.abs() <= 10.),
                                "invalid root geometry"
                            );
                        }
                        _ => bail!("unknown scene operation"),
                    }
                }
                ensure!(nodes.len() <= 512, "limit_exceeded");
                for node in nodes.values() {
                    let mut parent = node.parent_id.as_str();
                    let mut seen = BTreeSet::new();
                    seen.insert(node.node_id.as_str());
                    while parent != "root" {
                        ensure!(seen.insert(parent), "scene graph cycle");
                        parent = &nodes.get(parent).context("parent missing")?.parent_id;
                    }
                }
                navigation::Navigation::validate(p, &nodes)?;
                let mut bands = PopupBands::default();
                for node in self
                    .peers
                    .values()
                    .flat_map(|peer| peer.nodes.values())
                    .chain(nodes.values())
                {
                    if let Some(slot) = Self::panel_command(node).and_then(PopupSlot::for_panel) {
                        let distance = node
                            .distance_m
                            .context("popup slot requires spherical placement")?;
                        bands
                            .reserve(slot, node.size_m[1], distance)
                            .map_err(anyhow::Error::msg)?;
                    }
                }
                let cancelled: Vec<_> = self
                    .captures
                    .iter()
                    .filter_map(|(source, c)| {
                        let invalid = (|| {
                            if let Some((id, panel)) =
                                c.target.companion_key().and_then(Self::panel_key)
                            {
                                return id == p.id
                                    && nodes.get(panel).and_then(Self::panel_command).is_none();
                            }
                            let Target::Node(id, n) = &c.target else {
                                return false;
                            };
                            if *id != p.id {
                                return false;
                            }
                            let Some(node) = nodes.get(n) else {
                                return true;
                            };
                            if navigation::Navigation::changed_root(p, &nodes, n)
                                || !node.enabled || !node.visible
                                || p.nodes.get(n).is_some_and(|old| old.action_id != node.action_id)
                            { return true; }
                            let reference = (node.kind == "SurfaceReference").then(|| {
                                format!("{}:{}", node.window_server_generation, node.surface_id)
                            });
                            if reference != c.surface {
                                return true;
                            }
                            if reference.is_some() {
                                let mut current = node;
                                loop {
                                    if !current.visible || !current.enabled {
                                        return true;
                                    }
                                    if current.parent_id == "root" {
                                        break;
                                    }
                                    current = &nodes[&current.parent_id];
                                }
                                if node.rect[2] <= 0. || node.rect[3] <= 0. {
                                    return true;
                                }
                            }
                            false
                        })();
                        invalid.then(|| source.clone())
                    })
                    .collect();
                for source in cancelled {
                    self.pending_pointer = None;
                    if let Some(c) = self.captures.remove(&source) {
                        if let Target::Move(key) = &c.target {
                            self.bimanual.remove(key);
                        }
                        self.release_capture_surface(&c);
                        p.send(&self.session,"Cancel","0",json!({"capture_id":c.id,"interaction_id":c.interaction,"reason":"target removed"}))?;
                        self.count("cancellations");
                    }
                }
                self.expanded_orbs.retain(|_, key| {
                    !Self::panel_key(key).is_some_and(|(id, panel)| {
                        id == p.id && nodes.get(panel).and_then(Self::panel_command).is_none()
                    })
                });
                let has_task = |nodes: &BTreeMap<String, Node>| nodes.values().any(|n| {
                    n.navigation.as_ref().is_some_and(|r| r.layer == xr_component_ipc::PanelLayer::Task)
                });
                let mapped = p.role == Some(Role::SpatialApplet) && !has_task(&p.nodes)
                    && has_task(&nodes) && self.peers.values().any(|s| s.role == Some(Role::SurfaceProvider));
                self.commit_navigation(p, &nodes);
                p.nodes = nodes;
                p.spawn_frames.retain(|id, _| {
                    p.nodes.get(id).is_some_and(|n| {
                        n.visible && n.spatial_panel && n.spatial_policy == "head_horizon_spawn"
                    })
                });
                if let Some(head) = self.horizon_head {
                    Self::freeze_spawn_frames(p, head, self.panel_field());
                }
                p.root = root;
                p.revision = rev;
                self.changed();
                self.count("scene_transactions");
                if mapped {
                    self.to_endpoint("surface_provider", "AppletMapped",
                        json!({"app_id":p.endpoint,"pid":p.socket()?.peer_pid()?}))?;
                }
                p.send(
                    &self.session,
                    "SceneApplied",
                    request,
                    json!({"revision":rev.to_string()}),
                )?;
            }
            "WindowState" => {
                ensure!(p.role == Some(Role::SurfaceProvider), "wrong_role");
                let id = payload["surface_id"]
                    .as_str()
                    .context("surface id missing")?;
                ensure!(node_id(id), "invalid surface id");
                let mut state = payload.clone();
                state["window_server_generation"] = json!(p.generation);
                let owner_workspace = payload["parent_surface_id"]
                    .as_str()
                    .and_then(|parent| self.windows.get(&format!("{}:{parent}", p.generation)))
                    .and_then(|parent| parent.state["workspace"].as_u64());
                state["workspace"] = json!(
                    owner_workspace
                        .or_else(|| payload["workspace"].as_u64())
                        .or_else(|| self
                            .windows
                            .get(&format!("{}:{id}", p.generation))
                            .and_then(|w| w.state["workspace"].as_u64()))
                        .unwrap_or(self.workspace as u64)
                        .min(3)
                );
                let k = format!("{}:{id}", p.generation);
                let was_mapped = self
                    .windows
                    .get(&k)
                    .is_some_and(|w| w.state["mapped"] == true);
                let count = self.windows.len();
                ensure!(
                    count < 32 || self.windows.contains_key(&k),
                    "window limit exceeded"
                );
                let layout_changed = if let Some(w) = self.windows.get_mut(&k) {
                    w.update_protocol_state(state)
                } else {
                    // Initial size belongs to the new independent window only.
                    let scale = match (state["window_controls"].as_bool(), state["initial_size"].as_str()) {
                        (Some(true), Some("small")) => 0.8,
                        (Some(true), Some("large")) => 1.2,
                        _ => 1.0,
                    };
                    self.windows.insert(
                        k.clone(),
                        Window {
                            owner: p.id,
                            state,
                            width: 0,
                            height: 0,
                            pixels: Arc::default(),
                            position: [0.; 3],
                            rotation: [0.; 3],
                            placed: false,
                            size: [1.59 * scale, 1.1 * scale],
                            frame: 0,
                            last_submission: 0,
                            opaque: false,
                            minimized: false,
                            curved: false,
                        },
                    );
                    true
                };
                // The client shelf is designed at 1.24 m. Preserve its angular
                // metrics at Shell's 1.8 m spawn distance, without changing the
                // shared view-relative placement or manipulation controls.
                let w = self.windows.get_mut(&k).unwrap();
                if w.windowless_files() && w.frame == 0 {
                    w.size = [1.7422222 * 1.8 / 1.24, 0.98 * 1.8 / 1.24];
                    if !was_mapped && w.state["mapped"] == true {
                        // Replace the compositor's bufferless 800x600 placeholder
                        // before focus-only configures can shrink the SHM canvas.
                        p.send(
                            &self.session,
                            "WindowIntent",
                            "0",
                            json!({
                                "intent":"resize", "surface_id":id,
                                "window_server_generation":p.generation,
                                "width":1600, "height":900
                            }),
                        )?;
                    }
                }
                if !was_mapped
                    && self.windows[&k].state["mapped"] == true
                    && self.windows[&k].state["workspace"] == self.workspace
                    && (self.windows[&k].has_window_controls() || self.dialog_of_focus(&k))
                {
                    self.set_focus(Some(k.clone()))?;
                } else if was_mapped && self.windows[&k].state["mapped"] == false {
                    self.restore_surface_focus(&k)?;
                }
                self.state_dirty = true;
                self.dirty |= layout_changed;
                self.semantic_dirty |= layout_changed;
                p.send(
                    &self.session,
                    "WindowAccepted",
                    request,
                    json!({"surface_id":id}),
                )?;
            }
            "WindowRemoved" => {
                ensure!(p.role == Some(Role::SurfaceProvider), "wrong_role");
                self.remove_window(&format!(
                    "{}:{}",
                    p.generation,
                    payload["surface_id"].as_str().context("surface missing")?
                ))?;
            }
            "DmabufImport" => {
                ensure!(p.role == Some(Role::SurfaceProvider), "wrong_role");
                let id = payload["import_id"].as_str().context("missing import ID")?;
                ensure!(node_id(id), "invalid import ID");
                let feedback = self
                    .dmabuf_feedback
                    .as_ref()
                    .context("missing DMA-BUF feedback")?;
                match DmabufImage::from_packet(payload, packet.fds, feedback) {
                    Ok(image) => self.dmabuf_imports.push((format!("{}:{id}", p.id), image)),
                    Err(e) => p.send(
                        &self.session,
                        "DmabufImportResult",
                        request,
                        json!({"import_id":id,"success":false,"message":format!("{e:#}")}),
                    )?,
                }
            }
            "DmabufBufferCommit" => {
                let k = key(payload)?;
                let window = self.windows.get_mut(&k).context("unknown_surface")?;
                ensure!(
                    p.role == Some(Role::SurfaceProvider)
                        && window.owner == p.id
                        && payload["window_server_generation"] == p.generation,
                    "wrong DMA-BUF owner"
                );
                let frame = number(payload, "frame_id")?;
                ensure!(
                    frame > window.last_submission,
                    "non-monotonic DMA-BUF frame"
                );
                let id = payload["buffer_id"].as_str().context("missing buffer ID")?;
                ensure!(p.used_buffers.insert(id), "reused buffer ID");
                let feedback = self
                    .dmabuf_feedback
                    .as_ref()
                    .context("missing DMA-BUF feedback")?;
                let buffer = DmabufFrame::from_packet(payload, packet.fds, feedback)?;
                window.width = buffer.image.width;
                window.height = buffer.image.height;
                window.size[1] = window.size[0] * window.height as f32 / window.width as f32;
                window.frame = frame;
                window.last_submission = frame;
                if self.external_windows.insert(k.to_owned(), buffer.image.fourcc).is_none() {
                    window.pixels = Arc::default();
                    self.pending_damage.remove(&k);
                }
                self.dmabuf_updates
                    .push((format!("window:{k}"), Some(buffer)));
                self.dirty = true;
                self.count("dmabuf_commits");
            }
            "ShmBufferCommit" => {
                ensure!(
                    p.role == Some(Role::SurfaceProvider) && packet.fds.len() == 1,
                    "wrong_role or invalid FD count"
                );
                let k = key(payload)?;
                ensure!(
                    payload["window_server_generation"] == p.generation,
                    "stale_generation: invalid buffer generation"
                );
                let w = self.windows.get_mut(&k).context("unknown_surface")?;
                ensure!(w.owner == p.id, "wrong_role");
                let buffer = payload["buffer_id"].as_str().context("buffer id missing")?;
                let frame = number(payload, "frame_id")?;
                ensure!(
                    p.used_buffers.insert(buffer),
                    "invalid_buffer: reused snapshot"
                );
                if frame <= w.last_submission {
                    p.send(&self.session,"BufferRelease",request,json!({"window_server_generation":p.generation,"surface_id":payload["surface_id"],"buffer_id":buffer,"frame_id":frame.to_string(),"status":"rejected"}))?;
                    self.count("buffer_releases");
                    bail!("invalid_buffer: non-monotonic frame");
                }
                let opaque = payload["format"] == "xrgb8888";
                let result = (|| -> Result<(u32, u32, Option<PanelPixels>, Vec<[u32; 4]>)> {
                    let width = payload["width_px"].as_u64().context("width missing")?;
                    let height = payload["height_px"].as_u64().context("height missing")?;

                    let length = payload["length_bytes"].as_u64().context("length missing")?;
                    ensure!(
                        width > 0
                            && height > 0
                            && width <= 8192
                            && height <= 8192
                            && width * height * 4 <= 134217728
                            && length <= 134217728
                            && payload["fd_index"] == 0,
                        "invalid_buffer dimensions"
                    );
                    ensure!(
                        payload["colour_space"] == "srgb"
                            && ((payload["format"] == "argb8888"
                                && payload["alpha_mode"] == "premultiplied")
                                || (payload["format"] == "xrgb8888"
                                    && payload["alpha_mode"] == "opaque")),
                        "invalid_buffer format"
                    );
                    let snapshot = fs::File::from(
                        packet
                            .fds
                            .into_iter()
                            .next()
                            .context("snapshot FD missing")?,
                    );
                    let fd = snapshot.as_raw_fd();
                    let seals = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
                    let required = libc::F_SEAL_WRITE
                        | libc::F_SEAL_GROW
                        | libc::F_SEAL_SHRINK
                        | libc::F_SEAL_SEAL;
                    ensure!(
                        seals >= 0 && seals & required == required,
                        "invalid_buffer seals"
                    );
                    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
                    ensure!(
                        unsafe { libc::fstat(fd, &mut stat) } == 0 && length == stat.st_size as u64,
                        "invalid_buffer extent"
                    );
                    let damage = payload["damage_rects"]
                        .as_array()
                        .context("missing damage rectangles")?;
                    ensure!(damage.len() <= 256, "damage limit");
                    let mut regions = Vec::with_capacity(damage.len());
                    let (width_px, height_px) = (width as u32, height as u32);
                    for r in damage {
                        let [x, y, rw, rh] = <[u32; 4] as serde::Deserialize>::deserialize(r)
                            .context("damage must contain four unsigned pixel coordinates")?;
                        ensure!(
                            rw > 0
                                && rh > 0
                                && x <= width_px
                                && y <= height_px
                                && rw <= width_px - x
                                && rh <= height_px - y,
                            "invalid damage rectangle"
                        );
                        regions.push([x, y, x + rw, y + rh]);
                    }
                    let full = [0, 0, width_px, height_px];
                    let initialized = w.frame != 0
                        && !self.external_windows.contains_key(&k)
                        && (w.width, w.height, w.opaque) == (width_px, height_px, opaque);
                    ensure!(
                        initialized || regions.as_slice() == [full],
                        "new surface content requires a complete first rectangle"
                    );
                    let required: u64 = regions
                        .iter()
                        .map(|[l, t, r, b]| u64::from(r - l) * u64::from(b - t) * 4)
                        .sum();
                    ensure!(
                        length == required,
                        "packed SHM payload length does not match dirty rectangles"
                    );
                    if regions.is_empty() {
                        return Ok((width_px, height_px, None, regions));
                    }
                    // A sealed snapshot is immutable. A private read-only mapping also works
                    // on kernels that reject shared mappings of write-sealed files.
                    let packed = unsafe { memmap2::MmapOptions::new().map_copy_read_only(&snapshot) }
                        .context("map sealed damage")?;
                    let backing = match (&*w.pixels, initialized) {
                        (PanelPixels::Surface(backing), true) => std::rc::Rc::clone(backing),
                        (PanelPixels::Owned(bytes), true) => std::rc::Rc::new(RefCell::new(bytes.as_ref().clone())),
                        _ => std::rc::Rc::new(RefCell::new(vec![0; (width * height * 4) as usize])),
                    };
                    let initialized = initialized && matches!(&*w.pixels, PanelPixels::Surface(_));
                    let regions = shm_damage::apply(&mut backing.borrow_mut(), width_px, &packed, &regions, opaque, initialized);
                    if regions.is_empty() { return Ok((width_px, height_px, None, regions)); }
                    Ok((
                        width_px,
                        height_px,
                        Some(PanelPixels::Surface(backing)),
                        regions,
                    ))
                })();

                let release = if result.is_ok() {
                    "consumed"
                } else {
                    "rejected"
                };
                p.send(&self.session,"BufferRelease",request,json!({"window_server_generation":p.generation,"surface_id":payload["surface_id"],"buffer_id":buffer,"frame_id":frame.to_string(),"status":release}))?;
                self.count("buffer_releases");
                let (width, height, bytes, regions) = result?;
                self.count("shm_commits");
                let w = self.windows.get_mut(&k).unwrap();
                w.last_submission = frame;
                let Some(bytes) = bytes else {
                    return Ok(());
                };
                if self.external_windows.remove(&k).is_some() {
                    self.dmabuf_updates.push((format!("window:{k}"), None));
                    self.dirty = true;
                }
                if self.native_window_panels.contains_key(&k) {
                    let pending = self.pending_damage.entry(k.to_owned()).or_default();
                    if (w.width, w.height, w.opaque) != (width, height, opaque) {
                        pending.clear();
                    }
                    pending.extend(regions);
                }
                w.opaque = opaque;
                let previous_size = w.size;
                w.width = width;
                w.height = height;
                w.pixels = Arc::new(bytes);
                w.frame = frame;
                let logical_width = w.state["width"].as_f64().unwrap_or(width as f64) as f32;
                let logical_height = w.state["height"].as_f64().unwrap_or(height as f64) as f32;
                if !self
                    .captures
                    .values()
                    .any(|c| matches!(&c.target,Target::Resize(key,_) if key==&k))
                {
                    w.size[1] = w.size[0] * logical_height / logical_width.max(1.);
                }
                let size_changed = w.size != previous_size;
                self.refresh_window_panel(&k, size_changed);
            }
            "WindowIntent" => {
                ensure!(
                    matches!(p.role, Some(Role::ShellChrome | Role::SpatialApplet)),
                    "wrong_role"
                );
                if payload["intent"] == "launch"
                    && payload["app_id"].as_str().is_some_and(|id| self.select_running_task(id))
                {
                    p.send(&self.session, "IntentAccepted", request, payload.clone())?;
                } else if ["launch", "close", "resize"].contains(&payload["intent"].as_str().unwrap_or(""))
                {
                    if payload["intent"] != "launch" {
                        ensure!(self.windows.contains_key(&key(payload)?), "unknown_surface");
                    }
                    let app = payload["app_id"]
                        .as_str()
                        .map(|id| match id.trim_end_matches(".desktop") {
                            "org.openkylin.Zhiwei" => "xr-zhiwei",
                            endpoint => endpoint,
                        });
                    if payload["intent"] == "launch"
                        && self.peers.values().any(|peer| {
                            peer.role == Some(Role::SpatialApplet)
                                && Some(peer.endpoint.as_str()) == app
                                && !peer.nodes.is_empty()
                        })
                    {
                        p.send(
                            &self.session,
                            "IntentAccepted",
                            request,
                            json!({"success":true,"app_id":payload["app_id"]}),
                        )?;
                    } else {
                        self.forward_request(p.id, request, "WindowIntent", payload.clone())?;
                    }
                } else {
                    self.window_intent(payload.clone())?;
                    p.send(
                        &self.session,
                        "IntentAccepted",
                        request,
                        json!({"intent":payload["intent"]}),
                    )?;
                }
            }
            "SurfaceInputCancelled" => {
                ensure!(
                    p.role == Some(Role::SurfaceProvider) && payload["reason"] == "surface_removed",
                    "invalid surface input cancellation"
                );
                let epoch = number(payload, "focus_epoch")?;
                ensure!(
                    epoch <= self.focus_epoch && payload["surface_id"].is_string(),
                    "invalid cancelled focus epoch or surface"
                );
                self.count("surface_inputs_cancelled");
            }
            "FocusApplied" => {
                ensure!(p.role == Some(Role::SurfaceProvider), "wrong focus owner");
                let epoch = number(payload, "focus_epoch")?;
                let id = match &payload["surface_id"] {
                    Value::String(id) => Some(id.as_str()),
                    Value::Null => None,
                    _ => bail!("invalid acknowledged surface"),
                };
                let success = payload["success"]
                    .as_bool()
                    .context("invalid focus acknowledgement")?;
                self.acknowledge_focus(epoch, id, success)?;
            }
            "ComponentIntent" => {
                ensure!(
                    matches!(p.role, Some(Role::ShellChrome | Role::SpatialApplet)),
                    "wrong_role"
                );
                let endpoint = payload["endpoint"]
                    .as_str()
                    .context("missing destination endpoint")?;
                ensure!(
                    self.peers.values().any(|other| other.endpoint == endpoint
                        && matches!(other.role, Some(Role::ShellChrome | Role::SpatialApplet)))
                        || (p.endpoint == endpoint
                            && matches!(p.role, Some(Role::ShellChrome | Role::SpatialApplet))),
                    "wrong_role"
                );
                ensure!(
                    ["show", "hide", "toggle"].contains(&payload["intent"].as_str().unwrap_or("")),
                    "invalid component intent"
                );
                self.to_endpoint(endpoint, "ComponentCommand", payload.clone())?;
                p.send(&self.session, "IntentAccepted", request, payload.clone())?;
            }
            "TaskbarIntent" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                let mode = payload["mode"].as_str().context("taskbar mode missing")?;
                ensure!(["fixed", "follow"].contains(&mode), "invalid taskbar mode");
                self.taskbar_follow.set_mode(mode == "follow");
                self.changed();
                p.send(
                    &self.session,
                    "TaskbarApplied",
                    request,
                    json!({"mode":self.taskbar_follow.mode()}),
                )?;
            }
            "GetSpatialSettings" | "SetCompanionConvergence" | "SetSnapshotAccess" | "ApplySavedAether" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                match kind {
                    "SetCompanionConvergence" => self.fullscreen_convergence = serde_json::from_value(payload.clone())?,
                    "SetSnapshotAccess" => {
                        self.snapshot_access = serde_json::from_value(payload.clone())?;
                        if !self.snapshot_access {
                            self.cancel_trusted_snapshot()?;
                        }
                    }
                    "ApplySavedAether" => self.apply_cognitive_transaction(CognitiveTransaction {
                        placements: Vec::new(), theme: Some(serde_json::from_value(payload.clone())?),
                    })?,
                    _ => ensure!(payload.is_null() || payload == &json!({}), "unexpected settings query"),
                }
                use xr_agent_avatar::Skin;
                let skin = match self.agent_skin {
                    Skin::OpticalCrystalCore => "optical_crystal_core",
                    Skin::OrigamiSkyBird => "origami_sky_bird",
                    Skin::PorcelainSpirit => "porcelain_spirit",
                    Skin::LightOnly => "light_only",
                };
                p.send(&self.session, "SpatialSettings", request, json!({
                    "taskbar_mode": self.taskbar_follow.mode(),
                    "theme": self.aether_theme, "presets": self.aether_presets,
                    "skin": skin, "fullscreen_convergence": self.fullscreen_convergence,
                    "device_capability_profile": self.device_profile,
                    "horizontal_fov_deg": self.cognitive_fov(),
                    "snapshot_access": self.snapshot_access, "snapshot_events": self.snapshot_events,
                    "cognitive_widget_surfaces": self.peers.values().map(|peer| peer.widget_surfaces.len()).sum::<usize>(),
                    "companion_dock_available": self.companion_scene().is_some(),
                    "companion_presence": match self.agent_presence.as_ref().map(|p| &p.1) {
                        Some(xr_agent_avatar::Presence::Working { .. }) => "working",
                        Some(xr_agent_avatar::Presence::Deictic { .. }) => "deictic",
                        _ => "docked",
                    },
                }))?;
            }
            "CompanionSkin" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                let request_skin: xr_agent_avatar::SkinRequest =
                    serde_json::from_value(payload.clone())?;
                self.agent_skin = request_skin.skin;
                p.send(&self.session, "CompanionApplied", request, json!({}))?;
            }
            "CompanionPresence" => {
                ensure!(p.role == Some(Role::CognitiveAgent), "wrong_role");
                ensure!(
                    self.agent_presence
                        .as_ref()
                        .is_none_or(|state| state.0 == p.id),
                    "companion is controlled by another agent"
                );
                let presence: xr_agent_avatar::Presence = serde_json::from_value(payload.clone())?;
                let target = match &presence {
                    xr_agent_avatar::Presence::Deictic {
                        surface_id,
                        window_server_generation,
                    } => {
                        let key = format!("{window_server_generation}:{surface_id}");
                        ensure!(
                            self.windows
                                .get(&key)
                                .is_some_and(|window| self.visible_window(window)),
                            "unknown_surface: companion target is not visible"
                        );
                        Some(key)
                    }
                    _ => None,
                };
                self.agent_presence = Some((p.id, presence, target));
                p.send(&self.session, "CompanionApplied", request, json!({}))?;
            }
            "SystemState" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                self.system = payload.clone();
                self.system_owner = p.id;
                self.changed();
            }
            "WorkspaceIntent" => {
                let workspace = payload["workspace"].as_u64().context("workspace missing")?;
                ensure!(workspace < 4, "invalid workspace");
                self.cancel("source switched");
                self.workspace = workspace as u32;
                self.set_focus(None)?;
                self.changed();
                p.send(
                    &self.session,
                    "WorkspaceApplied",
                    request,
                    json!({"workspace":workspace}),
                )?;
            }
            "ApplicationFeedback" => {
                ensure!(
                    matches!(p.role, Some(Role::ShellChrome | Role::SpatialApplet)),
                    "wrong_role"
                );
                let app_id = payload["app_id"].as_str().context("app id missing")?;
                let kind = payload["kind"].as_str().context("feedback kind missing")?;
                let routed = self.queue_application_feedback(app_id, kind)?;
                p.send(
                    &self.session,
                    "RequestResult",
                    request,
                    json!({"routed":routed}),
                )?;
            }
            "GetClipboard" => {
                p.send(
                    &self.session,
                    "ClipboardChanged",
                    request,
                    self.clipboard.clone(),
                )?;
            }
            "ClipboardSet" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                ensure!(
                    payload["text"].as_str().is_some_and(|t| t.len() <= 60000),
                    "clipboard text limit"
                );
                self.to_endpoint("surface_provider", "ClipboardSet", payload.clone())?;
                p.send(
                    &self.session,
                    "IntentAccepted",
                    request,
                    json!({"intent":"clipboard"}),
                )?;
            }
            "ClipboardChanged" => {
                ensure!(p.role == Some(Role::SurfaceProvider), "wrong_role");
                ensure!(
                    payload["text"].as_str().is_none_or(|s| s.len() <= 60000),
                    "clipboard text limit"
                );
                self.clipboard = payload.clone();
                self.clipboard_owner = p.id;
                self.changed();
                self.broadcast("ClipboardChanged", payload.clone());
            }
            "TextCommit" | "KeyIntent" => {
                ensure!(p.role == Some(Role::ShellChrome), "wrong_role");
                let mut event = payload.clone();
                event["kind"] = json!(if kind == "TextCommit" { "text" } else { "key" });
                if let Some(target) = self.applet_input {
                    ensure!(p.endpoint == "system_ui", "applet input belongs to the spatial keyboard");
                    let peer = self.peers.get(&target).context("focused applet disconnected")?;
                    event["phase"] = json!("keyboard");
                    event["target_node_id"] = json!("entry");
                    ensure!(peer.send_event(&self.session,"InputEvent",event)?, "applet input unavailable");
                    p.send(&self.session,"InputAccepted",request,json!({}))?;
                } else {
                    self.surface_input_for(p.id, request, event)?;
                }
            }
            "DebugInput" => {
                ensure!(
                    self.debug && p.capabilities.iter().any(|c| c == "debug.v1"),
                    "missing_capability: debug input disabled"
                );
                if payload["kind"] == "ray_probe" {
                    let origin = vector::<3>(&payload["origin"])?;
                    let mut direction = vector::<3>(&payload["direction"])?;
                    let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
                    ensure!(length > 0.0001, "invalid ray");
                    for v in &mut direction {
                        *v /= length;
                    }
                    p.send(
                        &self.session,
                        "InputAccepted",
                        request,
                        json!({"ray_feedback":self.ray_feedback(origin, direction, "mouse")}),
                    )?;
                } else {
                    self.debug_input(payload)?;
                    p.send(&self.session, "InputAccepted", request, self.snapshot())?;
                }
            }
            _ => bail!("unknown message: {kind}"),
        }
        Ok(())
    }
    fn dialog_of_focus(&self, key: &str) -> bool {
        let Some(window) = self.windows.get(key) else {
            return false;
        };
        window.is_dialog()
            && self.navigation.surface_active
            && self.focus.as_ref().is_some_and(|focus| {
                window.parent_key().as_ref() == Some(focus)
                    && self.windows.get(focus).is_some_and(|parent| {
                        parent.owner == window.owner && self.visible_window(parent)
                    })
            })
    }

    // Follow the provider generation, never a title or an application identifier.
    // The seat must acknowledge the new focus before it can receive any input.
    fn restore_surface_focus(&mut self, gone: &str) -> Result<()> {
        let Some(mut key) = self.focus.clone() else {
            return Ok(());
        };
        for _ in 0..self.windows.len() {
            let Some(window) = self.windows.get(&key) else {
                break;
            };
            if key == gone {
                let parent = window.parent_key().filter(|parent| {
                    parent != gone
                        && self
                            .windows
                            .get(parent)
                            .is_some_and(|w| w.owner == window.owner && self.visible_window(w))
                });
                // A background dialog closing must not dismiss an active
                // spatial applet or redirect its next Back to the client.
                self.navigation.surface_active &= parent.is_some();
                return self.update_surface_focus(parent);
            }
            let Some(parent) = window.parent_key() else {
                break;
            };
            key = parent;
        }
        Ok(())
    }

    fn remove_window(&mut self, k: &str) -> Result<()> {
        if self.external_windows.remove(k).is_some() {
            self.dmabuf_updates.push((format!("window:{k}"), None));
        }
        self.pending_damage.remove(k);
        self.undo.forget_surface(k);
        if let Some(orbit) = &mut self.orbit {
            orbit.remove_window(k);
        }
        self.moves.remove(k);
        // A client popup can temporarily own the Wayland keyboard grab without
        // changing Shell's focused toplevel. Reassert that owner on destruction.
        // Keep the epoch: the ordered seat stream must still accept an Escape
        // release or an in-flight pointer release while restoring the same owner.
        let mut parent = self.windows.get(k).filter(|w| w.state["role"] == "popup");
        let mut restore_focus = false;
        let mut seen = BTreeSet::new();
        while let Some(w) = parent {
            let Some(id) = w.state["parent_surface_id"].as_str() else {
                break;
            };
            let Some(generation) = w.state["window_server_generation"].as_str() else {
                break;
            };
            let key = format!("{generation}:{id}");
            if !seen.insert(key.clone()) {
                break;
            }
            if self.focus.as_ref() == Some(&key) {
                restore_focus = true;
                break;
            }
            parent = self.windows.get(&key);
        }
        let sources: Vec<_> = self
            .captures
            .iter()
            .filter(|(_, c)| c.surface.as_deref() == Some(k))
            .map(|(source, _)| source.clone())
            .collect();
        for source in sources {
            self.cancel_source(&source, "target removed");
        }
        self.cancel_if(|t|matches!(t,Target::Window(key)|Target::Close(key)|Target::Move(key)|Target::Resize(key,_)|Target::Orb(key)|Target::Minimize(key)|Target::Curve(key) if key==k),"target removed");
        self.restore_surface_focus(k)?;
        if self.windows.remove(k).is_some() {
            self.changed();
        }
        if restore_focus {
            if self.provider_connected() {
                self.send_focus()?;
            }
        }
        Ok(())
    }
    fn provider_connected(&self) -> bool {
        self.peers
            .values()
            .any(|p| p.role == Some(Role::SurfaceProvider))
            || self
                .active_peer
                .as_ref()
                .is_some_and(|(_, endpoint, _, _)| endpoint == "surface_provider")
    }
    fn send_focus(&mut self) -> Result<()> {
        let w = self.focus.as_ref().map(|k| &self.windows[k]);
        let id = w.map(|w| {
            w.state["surface_id"]
                .as_str()
                .expect("validated surface ID")
        });
        let generation = w.map(|w| &w.state["window_server_generation"]);
        ensure!(
            self.pending_focus_acks.len() < 256,
            "unacknowledged focus change limit"
        );
        self.to_endpoint("surface_provider","FocusChanged",json!({"focus_epoch":self.focus_epoch.to_string(),"surface_id":id,"window_server_generation":generation}))?;
        self.pending_focus_acks
            .push_back((self.focus_epoch, id.map(str::to_owned)));
        Ok(())
    }
    fn acknowledge_focus(&mut self, epoch: u64, id: Option<&str>, success: bool) -> Result<()> {
        ensure!(
            self.pending_focus_acks
                .front()
                .is_some_and(|(sent, target)| *sent == epoch && target.as_deref() == id),
            "stale_focus_epoch: acknowledgement does not match oldest focus change"
        );
        self.pending_focus_acks.pop_front();
        if epoch == self.focus_epoch {
            self.focus_applied = success;
            self.flush_pending_surface_input()?;
            self.changed();
        } else {
            self.count("superseded_focus_acks");
        }
        Ok(())
    }
    fn set_focus(&mut self, k: Option<String>) -> Result<()> {
        self.end_applet_input()?;
        self.navigation.surface_active = k.is_some();
        self.update_surface_focus(k)
    }
    fn update_surface_focus(&mut self, k: Option<String>) -> Result<()> {
        if self.focus == k && self.focus_applied {
            return Ok(());
        }
        if self.focus != k {
            self.release_host_keys()?;
            self.application_feedback.clear();
            self.surface_feedback_source = None;
            self.last_clicks.clear();
            let sources: Vec<_> = self
                .captures
                .iter()
                .filter(|(_, c)| c.surface.is_some() && c.surface == self.focus)
                .map(|(source, _)| source.clone())
                .collect();
            for source in sources {
                self.cancel_source(&source, "application focus changed");
            }
        }
        if let Some(key) = &k {
            if let Some(w) = self.windows.get_mut(key) {
                let restoring = w.minimized;
                w.minimized = false;
                if restoring { self.clear_window_overlap(key); }
            }
        }
        self.pending_scroll = None;
        self.focus = k;
        self.focus_applied = false;
        self.pending_pointer = None;
        self.focus_epoch += 1;
        self.count("focus_changes");
        self.changed();
        if self.focus.is_none() && !self.provider_connected() {
            self.focus_applied = true;
            Ok(())
        } else {
            self.send_focus()
        }
    }
    fn queue_application_feedback(&mut self, app_id: &str, kind: &str) -> Result<bool> {
        let (amplitude, milliseconds) = match kind {
            "hover" => (0.12, 7),
            "context" => (0.45, 18),
            _ => bail!("unsupported application feedback"),
        };
        let Some(key) = self.focus.as_ref() else {
            return Ok(false);
        };
        let Some((surface, source, at)) = self.surface_feedback_source.as_ref() else {
            return Ok(false);
        };
        if !self.focus_applied
            || surface != key
            || !self
                .windows
                .get(key)
                .is_some_and(|w| w.state["app_id"] == app_id)
            || !["controller_ray:left", "controller_ray:right"].contains(&source.as_str())
            || at.elapsed() > Duration::from_millis(250)
        {
            return Ok(false);
        }
        self.application_feedback
            .insert(source.clone(), (Instant::now(), amplitude, milliseconds));
        self.count("application_feedback_routed");
        Ok(true)
    }

    pub fn take_application_feedback(&mut self, source: &str) -> Option<(f32, i64)> {
        self.application_feedback
            .remove(source)
            .and_then(|(at, amplitude, ms)| {
                (at.elapsed() <= Duration::from_millis(100)).then_some((amplitude, ms))
            })
    }

    fn surface_input(&self, mut payload: Value) -> Result<()> {
        ensure!(
            self.focus_applied,
            "stale_focus_epoch: focus not acknowledged"
        );
        let k = self.focus.as_ref().context("no focused surface")?;
        let w = &self.windows[k];
        payload["focus_epoch"] = json!(self.focus_epoch.to_string());
        payload["surface_id"] = w.state["surface_id"].clone();
        payload["window_server_generation"] = w.state["window_server_generation"].clone();
        self.to_endpoint("surface_provider", "SurfaceInput", payload)
    }
    // Reserve the complete bottom chrome, including the 32 px button, at its
    // real angular size. Keep the window at its requested binocular distance.
    fn above_elevation(eye: [f32; 3], position: [f32; 3], size: [f32; 2], logical: [f32; 2], floor: f32) -> [f32; 3] {
        let [x, y, z] = hyperspace_scene::spatial::sub(position, eye);
        let horizontal = x.hypot(z);
        let distance = horizontal.hypot(y);
        if horizontal < 0.001 { return position; }
        let bottom = size[1] / 2. + 48. * size[0] / logical[0].max(1.);
        let pitch = floor + bottom.atan2((distance - 0.016).max(0.01));
        if y.atan2(horizontal) >= pitch { return position; }
        let scale = distance * pitch.cos() / horizontal;
        [eye[0]+x*scale, eye[1]+distance*pitch.sin(), eye[2]+z*scale]
    }

    fn above_dock(eye: [f32; 3], position: [f32; 3], size: [f32; 2], logical: [f32; 2]) -> [f32; 3] {
        use xr_spatial_kit::taskbar as dock;
        let top = (dock::EYE_TO_CENTER[1] + dock::CENTER_SIZE[1]/2.)
            .atan2(dock::RADIUS_M + dock::CENTER_SIZE[1]/2.);
        Self::above_elevation(eye, position, size, logical, top + 3.0_f32.to_radians())
    }

    fn apply_layout(&mut self, windows: &[Value]) -> Result<()> {
        ensure!(!windows.is_empty(), "empty window layout");
        let (eye, _) = self
            .horizon_head
            .context("valid binocular head pose required for placement")?;
        let mut next = BTreeMap::new();
        for entry in windows {
            let k = key(entry)?;
            let window = self.windows.get(&k).context("unknown_surface")?;
            ensure!(
                !self
                    .captures
                    .values()
                    .any(|c| c.target.companion_key() == Some(&k)),
                "window is under direct manipulation"
            );
            let target = vector::<3>(&entry["position_m"])?;
            ensure!(
                target.iter().all(|v| v.abs() <= 10.),
                "invalid window position"
            );
            let target = if self.peers.values().any(|p| p.role == Some(Role::ShellChrome) && p.root.policy == xr_spatial_kit::taskbar::POLICY) {
                Self::above_dock(eye,target,window.size,Self::logical(window))
            } else { target };
            let motion = if window.placed {
                Some(crate::motion::WindowMotion::new(
                    eye,
                    window.position,
                    target,
                )?)
            } else {
                let ray = hyperspace_scene::spatial::sub(target, eye);
                ensure!(
                    hyperspace_scene::spatial::dot(ray, ray) >= 0.36,
                    "window must be at least 0.6 m from the centre eye"
                );
                None
            };
            ensure!(
                next.insert(k, (target, motion)).is_none(),
                "duplicate surface in layout"
            );
        }

        let mut previous = BTreeMap::new();
        for (key, (target, motion)) in next {
            let w = self.windows.get_mut(&key).expect("validated layout member");
            let old = PreviousPlacement {
                position: w.position,
                rotation: w.rotation,
                placed: w.placed,
                motion: self.moves.remove(&key),
            };
            if let Some(motion) = motion {
                self.moves.insert(key.clone(), motion);
            } else {
                w.position = target;
                w.rotation = hyperspace_scene::spatial::user_facing(target, eye);
                w.placed = true;
                self.changed();
            }
            previous.insert(key, old);
        }
        self.undo.0.push(SpatialUndo {
            placements: previous,
            geometry: BTreeMap::new(),
            theme: None,
        });
        Ok(())
    }

    fn undo_layout(&mut self) -> Result<()> {
        let previous = self
            .undo
            .0
            .pop()
            .context("no spatial transaction to undo")?;
        for (key, old) in previous.placements {
            let w = self
                .windows
                .get_mut(&key)
                .expect("removing a surface retires its transactions");
            self.dirty |= w.placed != old.placed;
            w.position = old.position;
            w.rotation = old.rotation;
            w.placed = old.placed;
            if let Some(&size) = previous.geometry.get(&key) {
                self.dirty |= w.size != size;
                w.size = size;
            }
            if let Some(motion) = old.motion {
                self.moves.insert(key, motion);
            } else {
                self.moves.remove(&key);
            }
        }
        self.placement_changed = true;
        self.state_dirty = true;
        if let Some(theme) = previous.theme {
            self.aether_restore_serial += 1;
            self.publish_aether_theme(theme);
        }
        Ok(())
    }

    fn window_intent(&mut self, payload: Value) -> Result<()> {
        let intent = payload["intent"].as_str().context("intent missing")?;
        if intent == "launch" {
            ensure!(
                payload["app_id"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.len() < 256),
                "invalid app id"
            );
            return self.to_endpoint("surface_provider", "WindowIntent", payload);
        }
        match intent {
            "orbit" => {
                let forward = match payload["direction"].as_str() {
                    Some("next") => true,
                    Some("previous") => false,
                    _ => bail!("orbit direction must be next or previous"),
                };
                return self.rotate_orbit(forward);
            }
            "undo" => return self.undo_layout(),
            "move" => return self.apply_layout(std::slice::from_ref(&payload)),
            "layout" => {
                let windows = payload["windows"]
                    .as_array()
                    .context("layout requires windows")?;
                return self.apply_layout(windows);
            }
            _ => {}
        }
        let k = key(&payload)?;
        ensure!(self.windows.contains_key(&k), "unknown_surface");
        match intent {
            "focus" => self.set_focus(Some(k)),
            "minimize" => {
                self.windows.get_mut(&k).unwrap().minimized = true;
                self.set_focus(None)?;
                self.changed();
                Ok(())
            }
            "curve" => {
                let w = self.windows.get_mut(&k).unwrap();
                w.curved = !w.curved;
                self.changed();
                Ok(())
            }
            "resize" | "close" => self.to_endpoint("surface_provider", "WindowIntent", payload),
            _ => bail!("unknown window intent"),
        }
    }
    pub fn host_focus(&mut self, focused: bool) -> Result<()> {
        self.navigation.host_keyboard_pointer = true;
        if self.focused && !focused {
            self.focused = false;
            self.host_pointer_visible = false;
            self.navigation.esc_down = false;
            self.cancel("host window lost focus");
            self.set_focus(None)?;
        }
        self.focused = focused;
        Ok(())
    }

    pub fn host_key(&mut self, keycode: u32, pressed: bool) -> Result<()> {
        if keycode == 1 {
            let edge = pressed && !self.navigation.esc_down;
            self.navigation.esc_down = pressed;
            if edge && self.focused { self.controller_back()?; }
            return Ok(());
        }
        if !self.focused || !self.focus_applied || self.focus.is_none() {
            return Ok(());
        }
        if self.host_keys.contains(&keycode) == pressed {
            return Ok(());
        }
        self.surface_input(json!({"kind":"key","keycode":keycode,"pressed":pressed}))?;
        if pressed {
            self.host_keys.insert(keycode);
        } else {
            self.host_keys.remove(&keycode);
        }
        Ok(())
    }

    fn release_host_keys(&mut self) -> Result<()> {
        while let Some(keycode) = self.host_keys.pop_first() {
            self.surface_input(json!({"kind":"key","keycode":keycode,"pressed":false}))?;
        }
        Ok(())
    }

    pub fn host_pointer_visible(&self) -> bool {
        self.host_pointer_visible
    }

    pub fn has_pointer_capture(&self, source: &str) -> bool {
        self.captures.contains_key(source)
    }
    pub fn cancel_pointer(&mut self, source: &str, reason: &str) {
        self.cancel_trusted_press(source);
        self.cancel_source(source, reason);
        self.last_clicks.remove(source);
        self.dirty |= self.hovers.remove(source).is_some();
        self.dirty |= self.expanded_orbs.remove(source).is_some();
        self.dirty |= self.companion_hovers.remove(source).is_some();
    }
    pub fn overlay_session(&self) -> Option<u64> {
        self.opaque_session.filter(|_| self.immersive_overlay || self.physical_approval_pending())
    }

    pub fn set_opaque_session(&mut self, session: Option<u64>) {
        if self.opaque_session != session {
            self.cancel("immersive session changed");
            self.opaque_session = session;
            self.immersive_overlay = false;
            self.immersive_controls = false;
            self.peers.remove(&IMMERSIVE_MENU);
            self.changed();
        }
    }

    pub fn hand_menu_eye(&self) -> Option<[f32; 3]> {
        if !self.focused || !self.ui_anchor_ready || !self.captures.is_empty() || self.physical_approval_pending() {
            return None;
        }
        self.horizon_head.map(|(eye, _)| hyperspace_scene::spatial::add(eye, self.ui_offset))
    }

    pub fn toggle_hand_menu(&mut self) -> Result<()> {
        if self.hand_menu_eye().is_some() && !self.toggle_immersive_menu()? {
            self.to_endpoint("system_ui", "ComponentCommand", json!({"panel":"control","intent":"toggle"}))?;
        }
        Ok(())
    }

    pub fn toggle_immersive_menu(&mut self) -> Result<bool> {
        if self.opaque_session.is_none() { return Ok(false); }
        if !self.immersive_overlay && self.horizon_head.is_none() { return Ok(true); }
        self.cancel("immersive menu");
        if self.immersive_overlay {
            self.peers.remove(&IMMERSIVE_MENU);
        } else {
            use xr_spatial_kit::Widget;
            let group = "immersive-menu";
            let widgets = [
                Widget::horizon_panel(group,[520.,104.],[0.52,0.104],0.,-5.,1.0),
                Widget::card("menu-background",[0.,0.,520.,104.],"panel.background").parent(group),
                Widget::button("exit-immersive",[20.,24.,232.,56.],"退出沉浸应用","exit","button.secondary").parent(group),
                Widget::button("menu-control",[268.,24.,232.,56.],"控制中心","control","button.primary").parent(group),
            ];
            let panel = self.local_panel(IMMERSIVE_MENU, Role::ShellChrome, widgets)?;
            self.peers.insert(IMMERSIVE_MENU, panel);
        }
        self.immersive_controls = false;
        self.immersive_overlay = !self.immersive_overlay;
        self.changed();
        Ok(true)
    }

    // CPU-side window pixels survive the OpenXR handoff. The new renderer has
    // an empty atlas and must upload the current desktop before its first frame.
    pub fn refresh_render_buffers(&mut self) {
        self.dirty = true;
    }
    pub fn set_xr_focus(&mut self, focused: bool) {
        if self.focused && !focused {
            self.navigation.esc_down = false;
            self.cancel("XR focus lost");
            let _ = self.set_focus(None);
        }
        self.focused = focused;
    }
    fn cancel_if(&mut self, predicate: impl Fn(&Target) -> bool, reason: &str) {
        let sources: Vec<_> = self
            .captures
            .iter()
            .filter(|(_, c)| predicate(&c.target))
            .map(|(s, _)| s.clone())
            .collect();
        for source in sources {
            self.cancel_source(&source, reason);
        }
    }
    fn cancel(&mut self, reason: &str) {
        self.application_feedback.clear();
        self.surface_feedback_source = None;
        self.last_clicks.clear();
        self.pending_scroll = None;
        let mut originals = BTreeMap::new();
        let mut grabs: Vec<_> = self
            .captures
            .values()
            .filter(|c| matches!(c.target, Target::Move(_)))
            .collect();
        grabs.sort_by_key(|c| c.id.parse::<u64>().unwrap_or(0));
        for c in grabs {
            if let Target::Move(k) = &c.target {
                originals
                    .entry(k.clone())
                    .or_insert((c.position, c.size, c.resize_rotation));
            }
        }
        let sources: Vec<_> = self.captures.keys().cloned().collect();
        for source in sources {
            self.cancel_source(&source, reason);
        }
        for (k, (position, size, rotation)) in originals {
            self.set_manipulation_geometry(&k, position, size, rotation);
        }
        self.dirty |= !self.hovers.is_empty() || !self.companion_hovers.is_empty();
        self.hovers.clear();
        self.dirty |= !self.expanded_orbs.is_empty();
        self.expanded_orbs.clear();
        self.companion_hovers.clear();
        self.last_aim = [None; 3];
        self.semantic_dirty |= !self.semantic_rays.is_empty();
        self.semantic_rays.clear();
    }
    fn cancel_source(&mut self, source: &str, reason: &str) {
        self.remember_aim(source, None);
        self.application_feedback.remove(source);
        if self
            .surface_feedback_source
            .as_ref()
            .is_some_and(|(_, active, _)| active == source)
        {
            self.surface_feedback_source = None;
        }
        self.last_clicks.remove(source);
        if let Some(c) = self.captures.remove(source) {
            if c.surface.is_some() {
                self.pending_pointer = None;
            }
            if let Target::Move(key) | Target::Resize(key, _) = &c.target {
                self.set_manipulation_geometry(key, c.position, c.size, c.resize_rotation);
                let _ = self.finish_grab(key, false);
            }
            self.release_capture_surface(&c);
            if let Target::Node(id, node) = c.target {
                if let Some(p) = self.peers.get(&id) {
                    let _=p.send(&self.session,"Cancel","0",json!({"target_node_id":node,"capture_id":c.id,"interaction_id":c.interaction,"reason":reason}));
                }
            }
            self.count("cancellations");
            self.dirty = true;
        }
    }
    fn release_capture_surface(&self, capture: &Capture) {
        if capture.button_sent
            && capture.surface.is_some()
            && capture.surface == self.focus
            && self.focus_applied
        {
            let _ = self.surface_input(
                json!({"kind":"pointer_button","button":capture.button,"pressed":false}),
            );
        }
    }
    fn node_rect(p: &Peer, node: &Node) -> [f32; 4] {
        let mut rect = node.rect;
        let mut parent = node.parent_id.as_str();
        for _ in 0..512 {
            if parent == "root" {
                break;
            }
            if let Some(n) = p.nodes.get(parent) {
                rect[0] += n.rect[0];
                rect[1] += n.rect[1];
                parent = &n.parent_id;
            } else {
                break;
            }
        }
        rect
    }
    fn hit_node(&self, p: &Peer, x: f32, y: f32) -> Option<(String, [f32; 2])> {
        if x < 0. || y < 0. || x > p.root.logical[0] || y > p.root.logical[1] {
            return None;
        }
        let mut hit = None;
        for n in self.ordered_nodes(p) {
            let r = Self::node_rect(p, n);
            if n.enabled
                && ["Button", "Slider", "SurfaceReference"].contains(&n.kind.as_str())
                && x >= r[0]
                && y >= r[1]
                && x <= r[0] + r[2]
                && y <= r[1] + r[3]
            {
                hit = Some((n.node_id.clone(), [x - r[0], y - r[1]]));
            }
        }
        hit
    }
    fn ordered_nodes<'a>(&self, p: &'a Peer) -> Vec<&'a Node> {
        if self.spatial_fast_path {
            // Preserve BTreeMap sibling order and depth-first preorder without
            // scanning all N nodes again for each of their N parents.
            let mut children: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
            for node in p.nodes.values() {
                children
                    .entry(node.parent_id.as_str())
                    .or_default()
                    .push(node);
            }
            let mut pending = children
                .get("root")
                .map(|v| v.iter().rev().copied().collect::<Vec<_>>())
                .unwrap_or_default();
            let mut out = Vec::with_capacity(p.nodes.len());
            while let Some(node) = pending.pop() {
                out.push(node);
                if let Some(next) = children.get(node.node_id.as_str()) {
                    pending.extend(next.iter().rev().copied());
                }
            }
            return out;
        }
        // Developer A/B/A reference; same live scene, no cached geometry.
        fn walk<'a>(p: &'a Peer, parent: &str, out: &mut Vec<&'a Node>) {
            for node in p.nodes.values().filter(|n| n.parent_id == parent) {
                out.push(node);
                walk(p, &node.node_id, out);
            }
        }
        let mut out = Vec::new();
        walk(p, "root", &mut out);
        out
    }
    fn emit_node(
        &mut self,
        id: u64,
        node: &str,
        phase: &str,
        local: [f32; 2],
        source: &str,
    ) -> Result<()> {
        if id == IMMERSIVE_MENU {
            if phase == "release" && self.immersive_overlay && self.captures.contains_key(source)
                && self.peers[&id].nodes.get(node).is_some_and(|n|
                    local[0] >= 0. && local[1] >= 0. && local[0] <= n.rect[2] && local[1] <= n.rect[3]) {
                match node {
                    "exit-immersive" => self.exit_session = self.opaque_session,
                    "menu-control" => {
                        self.to_endpoint("system_ui","ComponentCommand",json!({"panel":"control","intent":"show"}))?;
                        self.immersive_controls = true;
                        self.changed();
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        if self.peers.get(&id).is_some_and(|p| p.role == Some(Role::CognitiveAgent)) {
            return self.emit_cognitive_action(id, node, phase, local, source);
        }
        let p = self.peers.get(&id).context("component gone")?;
        let n = p.nodes.get(node).context("target gone")?;
        if phase == "release" && n.action_id == "entry" && n.enabled && p.role == Some(Role::SpatialApplet)
            && matches!(p.endpoint.as_str(), "xr-zhiwei" | "xr-settings") && local[0] >= 0. && local[1] >= 0.
            && local[0] <= n.rect[2] && local[1] <= n.rect[3]
        {
            self.to_endpoint("system_ui","ComponentCommand",json!({"panel":"keyboard","intent":"show"}))?;
            self.applet_input = Some(id);
        }
        self.event += 1;
        let (capture, interaction) = self
            .captures
            .get(source)
            .map(|c| (c.id.clone(), c.interaction.clone()))
            .unwrap_or_else(|| ("0".into(), self.event.to_string()));
        let value = n.min + (n.max - n.min) * (local[0] / n.rect[2].max(1.)).clamp(0., 1.);
        let pointer = if source.ends_with(":left") {
            "2"
        } else if source.ends_with(":right") {
            "3"
        } else {
            "1"
        };
        let wire_source = if source == HOST_POINTER_SOURCE {
            "mouse"
        } else {
            source.split(':').next().unwrap_or(source)
        };
        if p.send_event(&self.session,"InputEvent",json!({"event_id":self.event.to_string(),"pointer_id":pointer,"interaction_id":interaction,"capture_id":capture,"source":wire_source,"phase":phase,"target_node_id":node,"action_id":n.action_id,"local_x":local[0],"local_y":local[1],"value":value,"event_time_ns":monotonic().to_string(),"focus_epoch":self.focus_epoch.to_string()}))? {
            self.count("input_events");
        }
        Ok(())
    }
    fn debug_input(&mut self, payload: &Value) -> Result<()> {
        match payload["kind"].as_str().unwrap_or("pointer") {
            "spatial_fast_path" => {
                self.spatial_fast_path = payload["enabled"]
                    .as_bool()
                    .context("enabled must be bool")?;
                Ok(())
            }
            "controller_visuals" => {
                self.controller_visuals = match payload["mode"].as_str() {
                    Some("all") => 3,
                    Some("rays") => 2,
                    Some("none") => 0,
                    _ => bail!("controller visuals must be all, rays or none"),
                };
                // Diagnostic drawing only. Real input, poses and hit routing run.
                Ok(())
            }
            "cancel" => {
                let reason = payload["reason"].as_str().unwrap_or("developer cancel");
                if let Some(source) = payload["source"].as_str() {
                    self.cancel_pointer(source, reason);
                } else {
                    self.cancel(reason);
                }
                Ok(())
            }
            "key" | "text" | "scroll" | "pointer_motion" | "pointer_button" => {
                self.surface_input(payload.clone())
            }
            "ray" => {
                let origin = vector::<3>(&payload["origin"])?;
                let mut direction = vector::<3>(&payload["direction"])?;
                let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
                ensure!(length > 0.0001, "invalid ray");
                for v in &mut direction {
                    *v /= length;
                }
                let source = payload["source"].as_str().unwrap_or("mouse");
                ensure!(
                    ["mouse", "debug_ray:left", "debug_ray:right"].contains(&source),
                    "invalid debug pointer source"
                );
                if let Some(delta) = payload["depth_delta_m"].as_f64() {
                    ensure!(
                        delta.is_finite() && delta.abs() <= 0.25,
                        "invalid depth delta"
                    );
                    self.grab_depth(source, delta as f32);
                }
                let phase = payload["phase"].as_str().context("phase missing")?;
                if payload["squeeze"].as_bool().unwrap_or(false) {
                    self.ray_squeeze(origin, direction, phase, source)
                } else if let Some(delta) = payload.get("scroll") {
                    self.controller_scroll_at(source, origin, direction, vector::<2>(delta)?)
                } else {
                    let button = payload["button"].as_u64().unwrap_or(272);
                    ensure!([272, 273, 274].contains(&button), "invalid mouse button");
                    self.ray_button(origin, direction, phase, source, button as u32)
                }
            }
            "back" => self.controller_back(),
            "focus_lost" => {
                self.set_xr_focus(false);
                Ok(())
            }
            "pointer" => {
                let id = number(payload, "component_id")?;
                let peer = self.peers.get(&id).context("component not found")?;
                let phase = payload["phase"].as_str().context("phase missing")?;
                let (x, y) = if let Some(node) = payload["node_id"].as_str() {
                    let n = peer.nodes.get(node).context("node missing")?;
                    let r = Self::node_rect(peer, n);
                    (
                        r[0] + payload["local_x"].as_f64().unwrap_or(r[2] as f64 / 2.) as f32,
                        r[1] + payload["local_y"].as_f64().unwrap_or(r[3] as f64 / 2.) as f32,
                    )
                } else {
                    (
                        payload["x"].as_f64().context("x missing")? as f32,
                        payload["y"].as_f64().context("y missing")? as f32,
                    )
                };
                ensure!(x.is_finite() && y.is_finite(), "invalid pointer coordinate");
                let hit = if let Some(c) = self.captures.get("mouse") {
                    if let Target::Node(owner, node) = &c.target {
                        if *owner == id {
                            let r = Self::node_rect(
                                peer,
                                peer.nodes.get(node).context("capture target removed")?,
                            );
                            Some((node.clone(), [x - r[0], y - r[1]]))
                        } else {
                            self.hit_node(peer, x, y)
                        }
                    } else {
                        self.hit_node(peer, x, y)
                    }
                } else {
                    self.hit_node(peer, x, y)
                };
                self.pointer(hit.map(|(n, xy)| (Target::Node(id, n), xy)), phase, "mouse")
            }
            _ => bail!("unknown debug input kind"),
        }
    }
    fn pointer(
        &mut self,
        hit: Option<(Target, [f32; 2])>,
        phase: &str,
        source: &str,
    ) -> Result<()> {
        self.pointer_button(hit, phase, source, 272)
    }
    fn pointer_button(
        &mut self,
        hit: Option<(Target, [f32; 2])>,
        phase: &str,
        source: &str,
        button: u32,
    ) -> Result<()> {
        ensure!(
            [272, 273, 274].contains(&button),
            "unsupported mouse button"
        );
        ensure!(
            ["hover", "press", "drag", "release"].contains(&phase),
            "unknown pointer phase"
        );
        if !self.ui_anchor_ready {
            return Ok(());
        }
        if phase == "release" && !self.captures.contains_key(source) {
            return Ok(());
        }
        if phase == "release" && !self.focus_applied {
            self.pending_pointer = None;
        }
        if phase == "press" && self.select_navigation(hit.as_ref().map(|(target, _)| target))? {
            return Ok(());
        }
        if phase == "press" && self.applet_input.is_some() {
            let keep = match &hit {
                Some((Target::Node(id,node),_)) => self.peers.get(id).is_some_and(|p|
                    (self.applet_input == Some(*id) && p.nodes.get(node).is_some_and(|n| n.action_id == "entry"))
                    || (p.endpoint == "system_ui" && navigation::root_of(&p.nodes, node).is_some_and(|n| Self::panel_command(n) == Some("keyboard")))),
                _ => false,
            };
            if !keep { self.end_applet_input()?; }
        }
        if phase == "press" {
            ensure!(
                !self.captures.contains_key(source),
                "pointer already captured"
            );
            if let Some((target, xy)) = &hit {
                if let Target::Move(key) | Target::Resize(key, _) = target {
                    self.undo.forget_surface(key);
                    self.moves.remove(key);
                }
                self.event += 1;
                let initial_frame = match target {
                    Target::Move(k) | Target::Resize(k, _) => self.manipulation_frame(k),
                    _ => None,
                };
                let surface = match target {
                    Target::Window(k) => Some(k.clone()),
                    Target::Node(id, n) => self
                        .peers
                        .get(id)
                        .and_then(|p| p.nodes.get(n))
                        .filter(|n| n.kind == "SurfaceReference")
                        .map(|n| format!("{}:{}", n.window_server_generation, n.surface_id)),
                    _ => None,
                };
                // A legacy Wayland seat has one cursor/button stream. It does
                // not arbitrate independent spatial controls or two-hand grabs.
                if surface.is_some() && self.captures.values().any(|c| c.surface.is_some()) {
                    return Ok(());
                }
                if self.captures.values().any(|c| match (&c.target, target) {
                    (Target::Node(a, b), Target::Node(x, y)) => a == x && b == y,
                    (Target::Resize(a, _), Target::Resize(b, _) | Target::Move(b))
                    | (Target::Move(a), Target::Resize(b, _)) => a == b,
                    _ => false,
                }) {
                    return Ok(());
                }
                self.captures.insert(
                    source.into(),
                    Capture {
                        button,
                        button_sent: false,
                        click: None,
                        grab: None,
                        resize_rotation: initial_frame.map_or([0.; 3], |f| {
                            // Managed panels are always roll-free, like the window grab.
                            target
                                .companion_key()
                                .and_then(|k| self.windows.get(k))
                                .map_or_else(
                                    || hyperspace_scene::spatial::user_facing([0.; 3], f.normal()),
                                    |w| w.rotation,
                                )
                        }),
                        target: target.clone(),
                        resize_frame: match target {
                            Target::Resize(k, left) => self.companion_frame(
                                k,
                                if *left { "resize-left" } else { "resize-right" },
                            ),
                            _ => None,
                        },
                        size: initial_frame.map_or([0.; 2], |f| f.size),
                        logical: initial_frame.map_or([0.; 2], |f| f.logical),
                        surface,
                        id: self.event.to_string(),
                        interaction: self.event.to_string(),
                        start: *xy,
                        position: initial_frame.map_or([0.; 3], |f| f.position),
                    },
                );
            }
        }
        let projected = hit.is_some();
        let target = if let Some(c) = self.captures.get(source) {
            let xy = hit.as_ref().and_then(|(target, xy)| {
                if let Target::Node(IMMERSIVE_MENU, pressed) = &c.target {
                    if !matches!(target, Target::Node(IMMERSIVE_MENU, released) if released == pressed) {
                        return None;
                    }
                }
                Some(*xy)
            }).unwrap_or([-1., -1.]);
            Some((c.target.clone(), xy))
        } else {
            hit
        };
        if let Some((target, xy)) = target {
            match target {
                Target::Node(id, n) => {
                    if phase == "hover" {
                        let hover = (id, n.clone());
                        if self.hovers.get(source) != Some(&hover) {
                            self.hovers.insert(source.into(), hover);
                            self.dirty = true;
                        }
                    }
                    let node = self
                        .peers
                        .get(&id)
                        .and_then(|p| p.nodes.get(&n))
                        .context("target gone")?;
                    if node.kind == "SurfaceReference" {
                        let key = format!("{}:{}", node.window_server_generation, node.surface_id);
                        let w = self.windows.get(&key).context("referenced window gone")?;
                        let logical = Self::logical(w);
                        let local = [
                            xy[0] * logical[0] / node.rect[2],
                            xy[1] * logical[1] / node.rect[3],
                        ];
                        if !self
                            .captures
                            .iter()
                            .any(|(owner, c)| owner != source && c.surface.is_some())
                        {
                            self.pointer_surface(&key, local, phase, source, button)?;
                        }
                    } else {
                        self.emit_node(id, &n, phase, xy, source)?;
                    }
                }
                Target::Window(k) => {
                    if !self
                        .captures
                        .iter()
                        .any(|(owner, c)| owner != source && c.surface.is_some())
                    {
                        self.pointer_surface(&k, xy, phase, source, button)?;
                    }
                }
                Target::Orbit(forward) => {
                    if phase == "release" {
                        self.rotate_orbit(forward)?;
                    }
                }
                Target::Orb(k) => {
                    if (phase == "hover" || phase == "press")
                        && self.expanded_orbs.get(source) != Some(&k)
                    {
                        self.expanded_orbs.insert(source.to_owned(), k);
                        self.dirty = true;
                    }
                }
                Target::Minimize(k) => {
                    if phase == "release" {
                        self.windows
                            .get_mut(&k)
                            .context("window disappeared")?
                            .minimized = true;
                        self.set_focus(None)?;
                        self.changed();
                    }
                }
                Target::Curve(k) => {
                    if phase == "release" {
                        self.toggle_curve(&k);
                    }
                }
                Target::Close(k) => {
                    if phase == "release" && !self.close_panel(&k)? {
                        let Some(w) = self.windows.get(&k) else {
                            return Ok(());
                        };
                        self.window_intent(json!({"intent":"close","surface_id":w.state["surface_id"],"window_server_generation":w.state["window_server_generation"]}))?;
                    }
                }
                Target::Move(_) => { /* Updated from the 3D ray by spatial_ui. */ }
                Target::Resize(k, left) => {
                    if let Some(c) = self.captures.get(source).cloned() {
                        if projected && (phase == "drag" || phase == "release") {
                            self.resize_companion(&k, left, &c, xy);
                        }
                        if phase == "release" {
                            self.commit_window_resize(&k, c.logical, c.size)?;
                        }
                    }
                }
            }
        }
        if phase == "release" {
            if let Some(c) = self.captures.remove(source) {
                if let Target::Move(key) = c.target {
                    self.finish_grab(&key, true)?;
                }
            }
        }
        if phase != "hover" {
            self.dirty = true;
        }
        Ok(())
    }
    pub fn recenter_taskbar(&mut self) {
        let follow = self.taskbar_follow.mode() == "follow";
        self.taskbar_follow = crate::taskbar_follow::TaskbarFollow::default();
        self.taskbar_follow.set_mode(follow);
        self.leave_orbit();
        self.horizon_head = None;
        for peer in self.peers.values_mut() {
            peer.spawn_frames.retain(|id, _| {
                peer.nodes[id].spatial_policy == cognitive_widgets::POLICY
            });
        }
        self.dirty = true;
    }

    pub fn set_ui_anchor(&mut self, offset: Option<[f32; 3]>) {
        self.ui_anchor_ready = offset.is_some();
        self.ui_offset = offset.unwrap_or([0.; 3]);
    }

    fn freeze_spawn_frames(peer: &mut Peer, (eye, q): ([f32; 3], [f32; 4]), field: [Option<f32>;2]) -> bool {
        let yaw = (2. * (q[0] * q[2] + q[3] * q[1])).atan2(1. - 2. * (q[0] * q[0] + q[1] * q[1]));
        let (sin, cos) = yaw.sin_cos();
        let mut changed = false;
        for node in peer
            .nodes
            .values()
            .filter(|n| n.visible && n.spatial_panel && n.spatial_policy == "head_horizon_spawn")
        {
            if peer.spawn_frames.contains_key(&node.node_id) {
                continue;
            }
            let mut size = node.size_m;
            let position = if let Some(distance) = node.distance_m {
                let pitch = Self::panel_command(node)
                    .and_then(PopupSlot::for_panel)
                    .map_or(node.pitch_deg, PopupSlot::pitch);
                let (yaw, pitch, fitted) = navigation::fit(node,pitch,distance,field);
                size = fitted;
                hyperspace_scene::spatial::horizon_spawn(eye, q, yaw, pitch, distance)
            } else {
                let offset = node.position_m;
                hyperspace_scene::spatial::add(
                    eye,
                    [
                        cos * offset[0] + sin * offset[2],
                        offset[1] - 1.6,
                        -sin * offset[0] + cos * offset[2],
                    ],
                )
            };
            let rotation = hyperspace_scene::spatial::user_facing(position, eye);
            peer.spawn_frames.insert(
                node.node_id.clone(),
                hyperspace_scene::spatial::Frame::new(
                    position,
                    size,
                    node.logical_size,
                    rotation,
                ),
            );
            changed = true;
        }
        changed
    }

    fn enforce_window_budget(&mut self) {
        let limit = self.density.window_limit();
        for workspace in 0..4 {
            let mut windows: Vec<_> = self.windows.iter().filter(|(_, w)| {
                !w.minimized && w.state["mapped"] == true && w.has_window_controls()
                    && w.state["parent_surface_id"].is_null()
                    && w.state["workspace"].as_u64().unwrap_or(0) == workspace
                    && w.state["width"].as_u64().unwrap_or(0).saturating_mul(w.state["height"].as_u64().unwrap_or(0)) >= 800 * 600
            }).map(|(key, w)| (self.focus.as_ref() == Some(key), w.state["surface_id"].as_str()
                .and_then(|s| s.parse::<u64>().ok()).unwrap_or(0), key.clone())).collect();
            let excess = windows.len().saturating_sub(limit);
            if excess == 0 { continue; }
            windows.sort();
            for (_, _, key) in windows.into_iter().take(excess) {
                self.windows.get_mut(&key).unwrap().minimized = true;
            }
            self.dirty = true;
            self.semantic_dirty = true;
        }
    }

    fn clear_window_overlap(&mut self, key: &str) {
        let w = &self.windows[key];
        if !w.placed { return; }
        let safe = self.safe_window_position(key, w.position, w.size, w.rotation);
        if safe != w.position {
            let w = self.windows.get_mut(key).unwrap();
            w.position = safe;
            w.rotation = hyperspace_scene::spatial::user_facing(safe, self.horizon_head.unwrap().0);
        }
    }

    fn safe_window_position(&self, key: &str, position: [f32; 3], size: [f32; 2], rotation: [f32; 3]) -> [f32; 3] {
        use hyperspace_scene::spatial::Frame;
        let Some((eye, _)) = self.horizon_head else { return position };
        let Some(w) = self.windows.get(key) else { return position };
        if !w.has_window_controls() || !w.state["parent_surface_id"].is_null() || self.orbit.is_some() {
            return position;
        }
        let occupied: Vec<_> = self.windows.iter().filter(|(id, other)| {
            id.as_str() != key && self.visible_window(other) && other.has_window_controls() && other.state["parent_surface_id"].is_null()
        }).filter_map(|(id, _)| self.window_frame(id, 0)).collect();
        let mut frame = Frame::new(position, size, Self::logical(w), rotation);
        if w.curved { frame.curve = size[0] / spatial_ui::WINDOW_ARC; }
        placement::place(eye, frame, &occupied)
    }

    fn spawn_position(
        (eye, q): ([f32; 3], [f32; 4]),
        size: [f32; 2],
        logical: [f32; 2],
        occupied: &[hyperspace_scene::spatial::Frame],
    ) -> [f32; 3] {
        use hyperspace_scene::spatial::{Frame, horizon_spawn, user_facing};
        let center = Self::above_dock(eye, horizon_spawn(eye, q, 0., 0., 1.8), size, logical);
        placement::place(eye, Frame::new(center, size, logical, user_facing(center, eye)), occupied)
    }

    /// Only called with position-valid stereo views. A node freezes once per visible lifetime.
    pub fn observe_horizon_head(&mut self, position: [f32; 3], q: [f32; 4]) {
        self.horizon_head = None;
        if !self.ui_anchor_ready || !position.iter().chain(q.iter()).all(|n| n.is_finite()) {
            return;
        }
        let norm: f32 = q.iter().map(|n| n * n).sum();
        let forward = [
            2. * (q[0] * q[2] + q[3] * q[1]),
            1. - 2. * (q[0] * q[0] + q[1] * q[1]),
        ];
        if (norm - 1.).abs() > 0.01 || forward[0] * forward[0] + forward[1] * forward[1] < 0.0001 {
            return;
        }
        let head = (hyperspace_scene::spatial::sub(position, self.ui_offset), q);
        self.horizon_head = Some(head);
        // A window may arrive before the first valid stereo pose. Leave it
        // invisible until it can be placed in a real horizon frame.
        if self.windows.values().any(|w| !w.placed && w.state["mapped"] != false) {
            use hyperspace_scene::spatial::Frame;
            let mut occupied: Vec<_> = self.windows.iter()
                .filter(|(_, w)| self.visible_window(w) && w.has_window_controls())
                .filter_map(|(key, _)| self.window_frame(key, 0))
                .collect();
            for window in self.windows.values_mut().filter(|w| !w.placed && w.state["mapped"] != false) {
                let logical = Self::logical(window);
                let position = Self::spawn_position(head, window.size, logical, &occupied);
                window.position = position;
                window.rotation = hyperspace_scene::spatial::user_facing(position, head.0);
                window.placed = true;
                if window.has_window_controls() && window.state["parent_surface_id"].is_null() {
                    occupied.push(Frame::new(position, window.size, logical, window.rotation));
                }
                self.dirty = true;
            }
        }
        let field=self.panel_field();
        for peer in self.peers.values_mut() {
            if Self::freeze_spawn_frames(peer, head, field) {
                self.dirty = true;
            }
        }
    }

    pub fn invalidate_horizon_head(&mut self) {
        self.horizon_head = None;
    }

    /// Every opted-in root/panel uses one anchor; capturing any island freezes all.
    /// Actual application windows and unrelated System UI panels remain world locked.
    pub fn update_head(&mut self, position: [f32; 3], q: [f32; 4], dt: f32) -> bool {
        if !self.ui_anchor_ready || self.taskbar_captured() {
            return false;
        }
        if !self.peers.values().any(|p| {
            p.root.policy == "dock_lazy_follow"
                || p.nodes
                    .values()
                    .any(|n| n.spatial_panel && n.spatial_policy == "dock_lazy_follow")
        }) {
            return false;
        }
        self.taskbar_follow.update(
            hyperspace_scene::spatial::sub(position, self.ui_offset),
            q,
            dt,
        )
    }
    fn taskbar_captured(&self) -> bool {
        self.captures.values().any(|c| match &c.target {
            Target::Node(id, node) => self.peers.get(id).is_some_and(|p| {
                p.nodes
                    .get(node)
                    .is_some_and(|n| Self::node_policy(p, n) == "dock_lazy_follow")
            }),
            _ => false,
        })
    }
    fn logical(w: &Window) -> [f32; 2] {
        [
            w.state["width"].as_f64().unwrap_or(w.width as f64).max(1.) as f32,
            w.state["height"]
                .as_f64()
                .unwrap_or(w.height as f64)
                .max(1.) as f32,
        ]
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.cancel("peer disconnected");
        self.broadcast("SessionEnding", json!({"reason":"shell exit"}));
        // Closing a Unix socket with unread client packets can reset the peer
        // before it receives SessionEnding. Drain those packets until clients
        // close, with one bounded deadline shared by all peers.
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut pending: BTreeSet<_> = self
            .peers
            .values()
            .filter(|p| p.socket.is_some())
            .map(|p| p.id)
            .collect();
        while !pending.is_empty() && Instant::now() < deadline {
            pending.retain(|id| {
                self.peers[id]
                    .socket()
                    .and_then(|socket| socket.recv(2))
                    .is_ok()
            });
        }
        println!("XR_DESKTOP_ENDING_PENDING={}", pending.len());
        if fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
            let _ = fs::remove_file(&self.path);
        }
        println!("XR_DESKTOP_CLEANUP=1 {}", self.summary());
    }
}

#[path = "navigation.rs"]
mod navigation;
#[path = "cognitive.rs"]
mod cognitive;
#[path = "cognitive_widgets.rs"]
mod cognitive_widgets;
#[path = "orbit.rs"]
mod orbit;
#[path = "trusted_gate.rs"]
mod trusted_gate;

#[path = "shm_damage.rs"]
mod shm_damage;

#[path = "spatial_ui.rs"]
pub(crate) mod spatial_ui;

#[cfg(test)]
#[path = "taskbar_follow_test.rs"]
mod taskbar_follow_test;

#[path = "surface_interaction.rs"]
mod surface_interaction;
use surface_interaction::{SurfaceClick, SurfacePress};

#[test]
fn snapshot_ids_keep_exact_identity_across_gaps_and_reordering() {
    let mut ids = UsedSnapshotIds::default();
    for id in [2, 6, 4, 5, 1, 3, 0, u64::MAX, u64::MAX - 1] {
        assert!(ids.insert(&id.to_string()));
    }
    assert_eq!(
        ids.ranges,
        BTreeMap::from([(0, 6), (u64::MAX - 1, u64::MAX)])
    );
    for id in ["0", "2", "6", "18446744073709551615"] {
        assert!(!ids.insert(id));
    }
    for id in ["01", "+1", "18446744073709551616", "buffer", ""] {
        assert!(ids.insert(id));
        assert!(!ids.insert(id));
    }
    for id in 7..100_000 {
        assert!(ids.insert(&id.to_string()));
    }
    assert_eq!(ids.ranges.len(), 2);
}
