//! Scene handed from the window manager to a presentation backend.
use super::{Geometry, Panel};
use super::spatial::Frame;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sky {
    Clear,
    Qingkong,
    Liuxia,
    Xingye,
    Lingtou,
}

pub struct Scene<'a> {
    pub surfaces: &'a [Geometry],
    pub updated_panels: Option<&'a [Panel]>,
    pub theme: Sky,
    pub panorama_visible: bool,
    pub companion: Option<CompanionScene<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionModel {
    Crystal,
    Bird,
    Porcelain,
    Dot,
    Capsule,
    Halo,
}

impl CompanionModel {
    pub const ALL: [Self; 6] = [Self::Crystal, Self::Bird, Self::Porcelain, Self::Dot, Self::Capsule, Self::Halo];
}

#[derive(Clone, Copy)]
pub struct CompanionScene<'a> {
    pub model: CompanionModel,
    pub dock: Frame,
    pub focus: Option<Frame>,
    pub target: Option<(Frame, &'a str)>,
    pub progress: Option<f32>,
    pub fullscreen: bool,
}

impl<'a> CompanionScene<'a> {
    pub fn deictic_target(self) -> Option<&'a str> {
        self.target.filter(|_| !self.fullscreen).map(|(_, id)| id)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FormFactor {
    StandaloneHmd,
    WirelessStreamHmd,
    TetheredArGlasses,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackingDof {
    #[serde(rename = "3dof")]
    Three,
    #[serde(rename = "6dof")]
    Six,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BlendMode {
    Opaque,
    AlphaBlend,
    Additive,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Controller,
    Hand,
    HeadRay,
    EyeGaze,
    HostKeyboardPointer,
    Touchpad,
}
#[derive(serde::Serialize)]
pub struct DeviceCapabilityProfile {
    pub form_factor: FormFactor,
    pub tracking_dof: TrackingDof,
    #[serde(rename = "fov_horizontal_deg")]
    pub horizontal: FieldOfView,
    #[serde(rename = "fov_vertical_deg")]
    pub vertical: FieldOfView,
    pub supported_blend_modes: Vec<BlendMode>,
    pub input_capabilities: Vec<Input>,
}

#[derive(Debug, Copy, Clone, serde::Serialize)]
#[serde(transparent)]
pub struct FieldOfView(f64);
impl FieldOfView {
    pub fn degrees(angle: f64) -> Result<Self, &'static str> {
        if angle > 0.0 && angle < 180.0 {
            Ok(Self(angle))
        } else {
            Err("FOV must be between 0 and 180 degrees")
        }
    }
}

pub trait CompositorBackend {
    type Error;
    fn capabilities(&self) -> &DeviceCapabilityProfile;
    fn present(&mut self, scene: &Scene) -> Result<(), Self::Error>;
}
impl FieldOfView {
    pub fn as_degrees(&self) -> f64 {
        self.0
    }
}
