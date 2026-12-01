// SPDX-License-Identifier: GPL-3.0-or-later
#[derive(Clone, Copy)]
pub enum PopupSlot {
    Keyboard,
    Launcher,
}

impl PopupSlot {
    pub fn for_panel(command: &str) -> Option<Self> {
        match command {
            "keyboard" => Some(Self::Keyboard),
            "launcher" => Some(Self::Launcher),
            _ => None,
        }
    }

    pub fn pitch(self) -> f32 {
        match self {
            Self::Keyboard => -11.5,
            Self::Launcher => 8.0,
        }
    }
}

/// Evaluate all visible reservations before publishing a component transaction.
#[derive(Default)]
pub struct PopupBands {
    keyboard_top: Option<f32>,
    launcher_bottom: Option<f32>,
}

impl PopupBands {
    pub fn reserve(
        &mut self,
        slot: PopupSlot,
        height_m: f32,
        distance_m: f32,
    ) -> Result<(), &'static str> {
        let radius_deg = (0.5 * height_m / distance_m).atan().to_degrees();
        let previous = match slot {
            PopupSlot::Keyboard => self.keyboard_top.replace(slot.pitch() + radius_deg),
            PopupSlot::Launcher => self.launcher_bottom.replace(slot.pitch() - radius_deg),
        };
        if previous.is_some() {
            return Err("popup slot already occupied");
        }
        if let (Some(top), Some(bottom)) = (self.keyboard_top, self.launcher_bottom) {
            if bottom - top < 3.0 {
                return Err("popup panels exceed angular separation budget");
            }
        }
        Ok(())
    }
}
