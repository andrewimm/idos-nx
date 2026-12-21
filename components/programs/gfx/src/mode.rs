use alloc::vec::Vec;
use idos_api::graphics::types::PixelFormat;

#[derive(Copy, Clone, Default)]
pub struct SupportedVideoMode {
    pub mode_number: u16,
    pub width: u16,
    pub height: u16,
    pub bpp: u8,
    pub pitch: u16,
    pub framebuffer: u32,

    pub red_mask_size: u8,
    pub red_position: u8,
    pub green_mask_size: u8,
    pub green_position: u8,
    pub blue_mask_size: u8,
    pub blue_position: u8,
}

impl SupportedVideoMode {
    pub const fn new() -> Self {
        Self {
            mode_number: 0,
            width: 0,
            height: 0,
            bpp: 0,
            pitch: 0,
            framebuffer: 0,
            red_mask_size: 0,
            red_position: 0,
            green_mask_size: 0,
            green_position: 0,
            blue_mask_size: 0,
            blue_position: 0,
        }
    }
}

impl SupportedVideoMode {
    pub fn classify_format(&self) -> PixelFormat {
        match (
            self.bpp,
            self.red_mask_size,
            self.red_position,
            self.green_mask_size,
            self.green_position,
            self.blue_mask_size,
            self.blue_position,
        ) {
            (15, 5, 10, 5, 5, 5, 0) => PixelFormat::Rgb555,
            (15, 5, 0, 5, 5, 5, 10) => PixelFormat::Bgr555,
            (16, 5, 11, 6, 5, 5, 0) => PixelFormat::Rgb565,
            (16, 5, 0, 6, 5, 5, 11) => PixelFormat::Bgr565,
            (24, 8, 16, 8, 8, 8, 0) => PixelFormat::Rgb888,
            (24, 8, 0, 8, 8, 8, 16) => PixelFormat::Bgr888,
            (32, 8, 16, 8, 8, 8, 0) => PixelFormat::Xrgb8888,
            (32, 8, 8, 8, 16, 8, 24) => PixelFormat::Bgrx8888,
            (32, 8, 24, 8, 16, 8, 8) => PixelFormat::Rgbx8888,
            _ => PixelFormat::Custom,
        }
    }

    pub fn score_mode_closeness(
        &self,
        req_width: u16,
        req_height: u16,
        req_format: PixelFormat,
    ) -> u32 {
        // prioritize format over dimensions
        let format_penalty = if self.classify_format() == req_format {
            0
        } else {
            10000
        };
        let undersize_penalty = {
            let w_under = req_width.saturating_sub(self.width) as u32;
            let h_under = req_height.saturating_sub(self.height) as u32;
            // preference for modes that are at LEAST as large as requested
            (w_under * w_under + h_under * h_under) * 10000
        };
        let size_distance = {
            let w_diff = self.width.abs_diff(req_width) as u32;
            let h_diff = self.height.abs_diff(req_height) as u32;
            w_diff * w_diff + h_diff * h_diff
        };

        format_penalty + undersize_penalty + size_distance
    }
}

pub fn find_best_mode(
    modes: &[SupportedVideoMode],
    req_width: u16,
    req_height: u16,
    req_format: PixelFormat,
) -> Option<&SupportedVideoMode> {
    modes
        .iter()
        .min_by_key(|mode| mode.score_mode_closeness(req_width, req_height, req_format))
}

pub static mut SUPPORTED_MODES: Vec<SupportedVideoMode> = Vec::new();
/// The mode currently being displayed
pub static mut CURRENT_MODE: SupportedVideoMode = SupportedVideoMode::new();
/// The mode whose framebuffer backs the surface handed out by CreateSurface
pub static mut SURFACE_MODE: Option<SupportedVideoMode> = None;

pub fn find_best_supported_mode(
    req_width: u16,
    req_height: u16,
    req_format: PixelFormat,
) -> Option<&'static SupportedVideoMode> {
    unsafe { find_best_mode(&SUPPORTED_MODES, req_width, req_height, req_format) }
}
