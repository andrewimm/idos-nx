use idos_api::{
    graphics::types::{Capabilities, ModeInfo, OutputId, OutputInfo, Surface, SurfaceId},
    syscall::memory::{map_memory, unmap_memory},
};

use crate::mode::{SupportedVideoMode, CURRENT_MODE};

/// Return the capabilities of the graphics driver. This driver is a
/// ridiculously simple implementation that only supports 2D, linear framebuffer
/// graphics, on a single output.
/// paddr is the physical address of a Capabilities struct.
pub fn get_capabilities(paddr: u32) {
    let mapped_page = map_memory(None, 0x1000, Some(paddr & 0xfffff000)).unwrap();
    let mapped_addr = mapped_page + (paddr & 0xfff);
    let capabilities_ptr = mapped_addr as *mut Capabilities;
    unsafe {
        *capabilities_ptr = Capabilities {
            flags: 0,
            num_outputs: 1,
            max_width: 1920,
            max_height: 1080,
            supported_formats: 0x0000_00ff,
            _reserved: [0; 3],
        };
    }
    unmap_memory(mapped_page, 0x1000).unwrap();
}

/// Get information about the outputs managed by the graphics driver.
/// This driver only supports one output, so the driver will always write
/// a single OutputInfo struct to the buffer at paddr, and will ignore max_count.
/// Honestly all of this is a formality of the protocol.
pub fn get_outputs(paddr: u32, _max_count: u32) -> usize {
    let mapped_page = map_memory(None, 0x1000, Some(paddr & 0xfffff000)).unwrap();
    let mapped_addr = mapped_page + (paddr & 0xfff);
    let output_info_ptr = mapped_addr as *mut OutputInfo;
    unsafe {
        *output_info_ptr = OutputInfo {
            id: OutputId(1),
            flags: 0,           // meaning tbd
            preferred_width: 0, // no edid available
            preferred_height: 0,
        };
    }
    unmap_memory(mapped_page, 0x1000).unwrap();
    1
}

/// Get display modes supported by the specified output.
/// This driver only supports one output, so the output_id should always be 1.
/// paddr is the physical address of a buffer to write the mode information to.
/// It is an array of ModeInfo structs, and the driver will write up to
/// max_count modes to it. It is assumed that the buffer is large enough to
/// hold max_count ModeInfo structs.
/// Returns the number of modes written to the buffer.
pub fn get_modes(output_id: u32, paddr: u32, max_count: u32) -> usize {
    if output_id != 1 {
        return 0;
    }
    let mapped_page = map_memory(None, 0x1000, Some(paddr & 0xfffff000)).unwrap();
    let mapped_addr = mapped_page + (paddr & 0xfff);
    /*
    let mode_info_ptr = mapped_addr as *mut ModeInfo;
    let modes = [];
    let count = modes.len().min(max_count as usize);
    unsafe {
        for i in 0..count {
            *mode_info_ptr.add(i) = modes[i];
        }
    }
    count
    */
    unmap_memory(mapped_page, 0x1000).unwrap();
    0
}

pub fn set_scanout(
    output_id: u32,
    width: u32,
    height: u32,
    format: u32,
) -> Result<SupportedVideoMode, ()> {
    if output_id != 1 {
        return Err(());
    }
    let closest_mode =
        crate::mode::find_best_supported_mode(width as u16, height as u16, format.into())
            .cloned()
            .ok_or(())?;

    unsafe {
        crate::mode::CURRENT_MODE = closest_mode;
    }

    Ok(closest_mode)
}

pub fn create_surface(output_id: u32, width: u32, height: u32, format: u32) -> Result<Surface, ()> {
    if output_id != 1 {
        return Err(());
    }

    let current_mode = unsafe { CURRENT_MODE };
    // good enough for a single drawing layer
    let surface = Surface {
        id: SurfaceId(1),
        paddr: current_mode.framebuffer,
        width: current_mode.width as u32,
        height: current_mode.height as u32,
        stride: current_mode.pitch as u32,
        format: current_mode.classify_format(),
    };
    Ok(surface)
}
