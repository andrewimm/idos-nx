use idos_api::{
    graphics::types::{
        Capabilities, ModeInfo, OutputId, OutputInfo, PixelFormat, Surface, SurfaceId,
    },
    syscall::memory::{map_memory, unmap_memory},
};

use crate::mode::{SupportedVideoMode, CURRENT_MODE, SUPPORTED_MODES, SURFACE_MODE};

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
/// max_count modes to it. Only the page containing paddr is mapped, so the
/// list is also cut off at the end of that page.
/// Returns the number of modes written to the buffer.
pub fn get_modes(output_id: u32, paddr: u32, max_count: u32) -> usize {
    if output_id != 1 {
        return 0;
    }
    let mapped_page = map_memory(None, 0x1000, Some(paddr & 0xfffff000)).unwrap();
    let page_offset = paddr & 0xfff;
    let mode_info_ptr = (mapped_page + page_offset) as *mut ModeInfo;
    let fits_in_page = (0x1000 - page_offset as usize) / core::mem::size_of::<ModeInfo>();
    let max_count = (max_count as usize).min(fits_in_page);

    let mut count = 0;
    let supported_modes = unsafe { &*core::ptr::addr_of!(SUPPORTED_MODES) };
    for mode in supported_modes.iter() {
        if count >= max_count {
            break;
        }
        let format = mode.classify_format();
        if format == PixelFormat::Custom {
            // no way to describe this layout to the caller
            continue;
        }
        unsafe {
            core::ptr::write_volatile(
                mode_info_ptr.add(count),
                ModeInfo {
                    width: mode.width,
                    height: mode.height,
                    format,
                },
            );
        }
        count += 1;
    }
    unmap_memory(mapped_page, 0x1000).unwrap();
    count
}

/// The only surface this driver can provide is the linear framebuffer of a
/// VBE mode, so there is a single surface ID.
const FRAMEBUFFER_SURFACE: SurfaceId = SurfaceId(1);

/// Create a surface with the requested dimensions and format. The surface is
/// the framebuffer of the closest matching VBE mode, so the granted size may
/// differ from the request. Creating a new surface replaces the previous one;
/// nothing changes on screen until it is attached with SetScanout.
pub fn create_surface(width: u32, height: u32, format: u32) -> Result<Surface, ()> {
    let mode = crate::mode::find_best_supported_mode(width as u16, height as u16, format.into())
        .cloned()
        .ok_or(())?;

    unsafe {
        SURFACE_MODE = Some(mode);
    }

    Ok(Surface {
        id: FRAMEBUFFER_SURFACE,
        paddr: mode.framebuffer,
        width: mode.width as u32,
        height: mode.height as u32,
        stride: mode.pitch as u32,
        format: mode.classify_format(),
    })
}

/// Display a surface on the output. Returns the video mode that needs to be
/// set in order to show it, or None if that mode is already active.
pub fn set_scanout(output_id: u32, surface_id: u32) -> Result<Option<SupportedVideoMode>, ()> {
    if output_id != 1 || SurfaceId(surface_id) != FRAMEBUFFER_SURFACE {
        return Err(());
    }
    let mode = unsafe { SURFACE_MODE }.ok_or(())?;

    unsafe {
        if CURRENT_MODE.mode_number == mode.mode_number {
            return Ok(None);
        }
        CURRENT_MODE = mode;
    }

    Ok(Some(mode))
}
