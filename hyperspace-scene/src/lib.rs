pub mod backend;
pub mod coverage;
pub mod spatial;
use spatial::Frame;
use xr_component_ipc::Node;

/// Pixels needed on a cache miss. Geometry-only decorations use a transparent tile.
pub enum Tile<'a> {
    Transparent,
    CoverOutline,
    Node(&'a Node),
    ShellPanel {
        nodes: &'a [ShellPanelNode<'a>],
        backdrop: Option<&'a [u8]>,
        /// Half-open rectangle in the complete panel's raster coordinates.
        region: [u32; 4],
    },
    Window {
        width: u32,
        height: u32,
        bgra: &'a PanelPixels,
    },
    Resize {
        left: bool,
    },
    Icon(&'static str),
}
#[derive(Clone)]
pub struct ShellPanelNode<'a> {
    pub depth: f32,
    pub node: &'a Node,
    pub rect: [f32; 4],
    pub radius: f32,
    pub rim: f32,
    pub hovered: bool,
    pub pressed: bool,
}
use std::sync::Arc;

pub enum PanelPixels {
    Owned(Arc<Vec<u8>>),
    Surface(std::rc::Rc<std::cell::RefCell<Vec<u8>>>),
}
pub enum PixelBytes<'a> {
    Tile(&'a [u8]),
    Surface(std::cell::Ref<'a, Vec<u8>>),
}
impl std::ops::Deref for PixelBytes<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Tile(bytes) => bytes,
            Self::Surface(bytes) => bytes,
        }
    }
}
impl PanelPixels {
    pub fn owned(bytes: Vec<u8>) -> Self {
        Self::Owned(Arc::new(bytes))
    }

    pub fn read(&self) -> PixelBytes<'_> {
        match self {
            Self::Owned(bytes) => PixelBytes::Tile(bytes),
            Self::Surface(bytes) => PixelBytes::Surface(bytes.borrow()),
        }
    }
}
impl Default for PanelPixels {
    fn default() -> Self {
        Self::owned(Vec::new())
    }
}
#[derive(Clone)]
pub struct Panel {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<PanelPixels>,
    /// Half-open pixel rectangles since the previous delivery. New tiles initialize in full.
    pub damage: Option<Vec<[u32; 4]>>,
}

/// Origin of a surface's color. GPU resources stay in the presentation backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceSource {
    PanelRaster,
    ImportedBuffer(String),
    AnalyticGlass,
    ShadowMask,
}

#[derive(Clone, PartialEq)]
pub struct Geometry {
    /// Disjoint footer controls with the same owner and physical lift share a depth plane.
    pub footer_plane: Option<usize>,
    pub source: SurfaceSource,
    pub id: String,
    pub frame: Frame,
    pub radius: f32,
    pub rim: f32,
    pub border: f32,
    pub material: f32,
    pub anchor: [f32; 3],
    pub group: String,
    pub layer: f32,
    pub tint: [f32; 4],
    pub controls: [f32; 4],
}
