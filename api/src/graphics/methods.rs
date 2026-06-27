//! The graphics subsystem works by sending commands to the driver over IPC.
//!
//! The typical startup sequence is:
//!
//!  1. GetCapabilities -> Learn what the driver can do, including acceleration
//!       and 3d. Fetch supported formats.
//!  2. GetOutputs -> Enumerate outputs, pick a connected output id
//!  3. GetModes(output_id) -> Supported modes for that output
//!  4. SetScanout(output_id, mode) -> Set the mode, read back the effective
//!       mode from the reply. This may be different from the requested mode if
//!       the driver does not support it.
//!  5. CreateSurface(output_id, width, height, format) -> Create a back buffer
//!       surface. Must use the dimensions from the effective mode, and a
//!       supported pixel format. Returns a Surface.
//!  6. Map the surface's physical address to the process's virtual address
//!       space, and write pixels to it.
//!  7. Present(surface_id) -> Present the surface to the output. The driver
//!       will return immediately, but fences can be used to detect completion.

use super::types::{Capabilities, ModeInfo, OutputInfo, PixelFormat, Surface, SurfaceId};

/// Commands that can be handled by a GPU driver.
/// These start at 0x100 to avoid conflicts with legacy commands that correspond
/// to raw VBE methods.
#[repr(u32)]
pub enum GraphicsMethod {
    GetCapabilities = 0x100,
    GetOutputs = 0x101,
    GetModes = 0x102,
    SetScanout = 0x103,
    CreateSurface = 0x104,
    DestroySurface = 0x105,
    Present = 0x106,
}

pub fn submit_graphics_method(method: GraphicsMethod, signal: *mut u32, args: [u32; 5]) {}
