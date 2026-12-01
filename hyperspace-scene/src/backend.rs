//! Scene handed from the window manager to a presentation backend.
use super::{Geometry, Panel};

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
}

#[derive(Debug, PartialEq, Eq)]
pub enum FormFactor {
    StandaloneHmd,
    WirelessStreamHmd,
    TetheredArGlasses,
}
#[derive(Debug, PartialEq, Eq)]
pub enum TrackingDof {
    Three,
    Six,
}
#[derive(Debug, PartialEq, Eq)]
pub enum BlendMode {
    Opaque,
    AlphaBlend,
    Additive,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Controller,
    Hand,
    HeadRay,
    EyeGaze,
    HostKeyboardPointer,
    Touchpad,
}
pub struct DeviceCapabilityProfile {
    pub form_factor: FormFactor,
    pub tracking_dof: TrackingDof,
    pub horizontal: FieldOfView,
    pub vertical: FieldOfView,
    pub supported_blend_modes: Vec<BlendMode>,
    pub input_capabilities: Vec<Input>,
}

#[derive(Debug, Copy, Clone)]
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
