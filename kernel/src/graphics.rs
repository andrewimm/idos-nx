use core::sync::atomic::Ordering;

use alloc::{boxed::Box, vec::Vec};
use idos_api::{
    graphics::{
        methods::GraphicsMethod,
        types::{ModeInfo, OutputId, OutputInfo, PixelFormat, Surface},
    },
    ipc::Message,
};

use crate::{
    exec::exec_program,
    memory::address::VirtualAddress,
    sync::futex::futex_wait,
    task::{
        actions::{handle::create_task, send_message},
        id::AtomicTaskID,
        paging::get_current_physical_address,
    },
};

static GFX_TASK: AtomicTaskID = AtomicTaskID::new(0xffff_ffff);

pub fn register_graphics_driver(path: &str) {
    let (_, gfx_task) = create_task();
    let _ = exec_program(gfx_task, path);

    GFX_TASK.swap(gfx_task, Ordering::SeqCst);
}

#[derive(Copy, Clone, Default)]
pub struct VbeModeInfo {
    pub width: u16,
    pub height: u16,
    pub pitch: u16,
    pub bpp: u8,
    pub framebuffer: u32,
}

pub fn get_vbe_mode_info(mode_info: &mut VbeModeInfo, mode: u16) {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    let mode_info_addr = VirtualAddress::new(mode_info as *mut VbeModeInfo as u32);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: 0x11, // get VBE mode info
            args: [
                mode as u32,
                get_current_physical_address(signal_addr).unwrap().as_u32(),
                get_current_physical_address(mode_info_addr)
                    .unwrap()
                    .as_u32(),
                0,
                0,
                0,
            ],
        },
        0xffff_ffff,
    );
    futex_wait(signal_addr, 0, None);
}

pub fn set_vbe_mode(mode: u16) {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: 0x12,
            args: [
                mode as u32,
                get_current_physical_address(signal_addr).unwrap().as_u32(),
                0,
                0,
                0,
                0,
            ],
        },
        0xffff_ffff,
    );
    futex_wait(signal_addr, 0, None);
}

pub fn set_display_start_point(x: u16, y: u16) {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: 0x17,
            args: [
                x as u32,
                y as u32,
                get_current_physical_address(signal_addr).unwrap().as_u32(),
                0,
                0,
                0,
            ],
        },
        0xffff_ffff,
    );
    futex_wait(signal_addr, 0, None);
}

// == new graphics API ==

pub fn send_driver_command(
    method: u32,
    signal_ptr: VirtualAddress,
    args: [u32; 5],
) -> Result<(), ()> {
    let signal_paddr = get_current_physical_address(signal_ptr).ok_or(())?.as_u32();
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: method,
            args: [signal_paddr, args[0], args[1], args[2], args[3], args[4]],
        },
        0xffff_ffff,
    );
    Ok(())
}

pub fn get_outputs(max_outputs: Option<usize>) -> Result<Vec<OutputInfo>, ()> {
    let max = match max_outputs {
        Some(max) => max,
        None => 8,
    };
    let mut outputs = Vec::<OutputInfo>::with_capacity(max);
    if max == 0 {
        return Ok(outputs);
    }
    for _ in 0..max {
        outputs.push(OutputInfo::default());
    }
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    let outputs_addr = VirtualAddress::new(outputs.as_mut_ptr() as u32);
    send_driver_command(
        GraphicsMethod::GetOutputs as u32,
        signal_addr,
        [
            get_current_physical_address(outputs_addr)
                .ok_or(())?
                .as_u32(),
            max as u32,
            0,
            0,
            0,
        ],
    );
    futex_wait(signal_addr, 0, None);

    let written = match unsafe { *signal } {
        0xffffffff => 0, // sentinel for no outputs
        n => n,
    };

    outputs.truncate(written as usize);

    Ok(outputs)
}

/// Request to set the output's full scanout mode. Returns the actual mode that
/// was set. The driver has the discretion to select a different, closest-match
/// mode if the requested mode is not supported.
pub fn set_scanout(
    output_id: OutputId,
    req_width: u16,
    req_height: u16,
    format: PixelFormat,
) -> Result<(u16, ModeInfo), ()> {
    let mut mode_info = Box::<ModeInfo>::new(ModeInfo::default());
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    let mode_info_addr = VirtualAddress::new(&mut *mode_info as *mut ModeInfo as u32);
    send_driver_command(
        GraphicsMethod::SetScanout as u32,
        signal_addr,
        [
            *output_id,
            req_width as u32,
            req_height as u32,
            format as u32,
            get_current_physical_address(mode_info_addr)
                .ok_or(())?
                .as_u32(),
        ],
    )?;
    futex_wait(signal_addr, 0, None);

    Ok((*signal as u16, *mode_info))
}

/// Allocate a presentable buffer for the given output, and returns a Surface.
/// The surface is always linear. Granted dimensions may exceed requested
/// dimensions, since the driver may need to round up, but the caller must honor
/// the stride provided in the Surface struct.
/// Each new allocated scanout surface is guaranteed to not overlap with the
/// rest. To tell the driver to draw the surface, you need to call Present.
pub fn create_surface(
    output_id: OutputId,
    width: u16,
    height: u16,
    format: PixelFormat,
) -> Result<Surface, ()> {
    let mut surface = Box::<Surface>::new(Surface::default());
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    let surface_addr = VirtualAddress::new(&mut *surface as *mut Surface as u32);
    send_driver_command(
        GraphicsMethod::CreateSurface as u32,
        signal_addr,
        [
            *output_id,
            width as u32,
            height as u32,
            format as u32,
            get_current_physical_address(surface_addr)
                .ok_or(())?
                .as_u32(),
        ],
    );
    futex_wait(signal_addr, 0, None);
    Ok(*surface)
}
