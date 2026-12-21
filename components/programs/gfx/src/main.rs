#![no_std]
#![no_main]

extern crate alloc;
extern crate idos_api;
extern crate idos_sdk;

use idos_api::{
    compat::VMRegisters,
    graphics::{
        methods::GraphicsMethod,
        types::Surface,
    },
    io::{
        read_message_op,
        sync::{read_sync, write_sync},
        Handle, Message,
    },
    syscall::{
        exec::enter_8086,
        io::{
            append_io_op, block_on_wake_set, create_message_queue_handle, create_wake_set,
            futex_wake,
        },
        memory::{map_memory, unmap_memory},
    },
};
use idos_sdk::log::SysLogger;
use realmode::video_bios_interrupt;
use vbe::{set_vbe_mode, set_vga_mode, VbeModeInfo};

pub mod methods;
pub mod mode;
pub mod realmode;
pub mod vbe;

#[no_mangle]
pub extern "C" fn main() {
    let mut logger = SysLogger::new("VGAGFX");

    let message_queue = create_message_queue_handle();
    let mut incoming_message = Message::empty();

    // Identity-map the bottom page, so we can read the IVT
    idos_api::syscall::memory::map_memory(
        Some(0x0000_0000),
        0x1000, // 4KB
        Some(0x0000_0000),
    )
    .unwrap();

    // Identity-map BIOS code (0xA0000 - 0xFFFFF), so we can run BIOS interrupts
    let bios_area_size = 0x0010_0000 - 0x000a_0000;
    map_memory(Some(0x000a_0000), bios_area_size, Some(0x000a_0000)).unwrap();

    // Map a page to store the stack in 8086 mode. Put it somewhere low
    let stack_frame = map_memory(Some(0x0000_8000), 0x1000, None).unwrap();
    let stack_top = stack_frame + 0x1000;

    let mut vm_regs = VMRegisters {
        eax: 0x00,
        ebx: 0x00,
        ecx: 0x00,
        edx: 0x00,
        esi: 0x00,
        edi: 0x00,
        ebp: 0x00,
        eip: 0x00,
        esp: stack_top,
        eflags: 0x2,
        cs: 0,
        ss: 0,
        es: 0,
        ds: 0,
        fs: 0,
        gs: 0,
    };

    let wake_set = create_wake_set();
    let mut message_read = read_message_op(&mut incoming_message);
    append_io_op(message_queue, &message_read, Some(wake_set));

    logger.log("VGA graphics driver started");

    {
        let vbe_info = match self::vbe::get_vbe_info(&mut vm_regs, stack_top) {
            Ok(info) => info,
            Err(_) => {
                logger.log("Failed to get VBE info");
                return;
            }
        };

        let vbe_version = vbe_info.version;
        logger.log_fmt(format_args!(
            "VBE Info: Version: {:X}, Total Memory {} bytes, Mode ptr: {:08X}",
            vbe_version,
            vbe_info.get_total_memory_bytes(),
            vbe_info.get_video_mode_ptr(),
        ));

        // iterate over all supported modes, and build a list of ones that our
        // driver can use (supported color depth, linear framebuffer, etc)
        let modes_iter = vbe_info.get_video_modes();
        for mode in modes_iter {
            if let Ok(mode_info) = self::vbe::get_mode_info_struct(mode, &mut vm_regs, stack_top) {
                if !mode_info.is_supported() {
                    continue;
                }
                if !mode_info.is_graphics_mode() {
                    continue;
                }
                if mode_info.get_memory_model() != 6 {
                    // not a direct color mode
                    continue;
                }
                let supported_mode = mode_info.to_supported_video_mode(mode);

                logger.log_fmt(format_args!(
                    "Supported mode: {:X} {}x{}, format: {}",
                    mode,
                    supported_mode.width,
                    supported_mode.height,
                    supported_mode.classify_format() as u32
                ));
                unsafe {
                    self::mode::SUPPORTED_MODES.push(supported_mode);
                }
            }
        }
    }

    loop {
        if message_read.is_complete() {
            match incoming_message.message_type {
                0x01 => {
                    // set VGA mode
                    let mode = incoming_message.args[0] as u8;
                    if let Some(signal_ptr) = map_signal(incoming_message.args[1]) {
                        set_vga_mode(mode, &mut vm_regs, stack_top);
                        unsafe {
                            *signal_ptr = 1;
                        }
                        futex_wake(signal_ptr as u32, 1);
                        unmap_signal(signal_ptr);
                    }
                }
                0x10 => {
                    // get VBE modes
                }
                0x11 => {
                    // get VBE mode info
                    let mode = incoming_message.args[0] as u16;
                    if let Some(signal_ptr) = map_signal(incoming_message.args[1]) {
                        get_vbe_mode_info(mode, incoming_message.args[2], &mut vm_regs, stack_top);

                        unsafe {
                            *signal_ptr = 1;
                        }
                        futex_wake(signal_ptr as u32, 1);
                        unmap_signal(signal_ptr);
                    }
                }
                0x12 => {
                    // set VBE mode
                    let mode = incoming_message.args[0] as u16;
                    if let Some(signal_ptr) = map_signal(incoming_message.args[1]) {
                        set_vbe_mode(mode, &mut vm_regs, stack_top);
                        unsafe {
                            *signal_ptr = 1;
                        }
                        futex_wake(signal_ptr as u32, 1);
                        unmap_signal(signal_ptr);
                    }
                }
                0x13 => {
                    // get current VBE mode
                }

                0x17 => {
                    // set display start point
                    let x = incoming_message.args[0] as u16;
                    let y = incoming_message.args[1] as u16;

                    if let Some(signal_ptr) = map_signal(incoming_message.args[2]) {
                        vm_regs.ecx = x as u32;
                        vm_regs.edx = y as u32;
                        video_bios_interrupt(0x4F07, &mut vm_regs, stack_top);

                        unsafe {
                            *signal_ptr = 1;
                        }
                        futex_wake(signal_ptr as u32, 1);
                        unmap_signal(signal_ptr);
                    }
                }

                n if n == GraphicsMethod::GetOutputs as u32 => {
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        let written = methods::get_outputs(
                            incoming_message.args[1],
                            incoming_message.args[2],
                        );

                        unsafe {
                            *signal_ptr = written as u32;
                        }
                        futex_wake(signal_ptr as u32, 1);
                        unmap_signal(signal_ptr);
                    }
                }
                n if n == GraphicsMethod::GetCapabilities as u32 => {
                    // args are: [signal_paddr, capabilities_paddr, ..]
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        methods::get_capabilities(incoming_message.args[1]);
                        respond(signal_ptr, 1);
                    }
                }
                n if n == GraphicsMethod::GetModes as u32 => {
                    // args are: [signal_paddr, output_id, modes_paddr, max_modes, ..]
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        let written = methods::get_modes(
                            incoming_message.args[1],
                            incoming_message.args[2],
                            incoming_message.args[3],
                        );
                        respond(signal_ptr, written as u32);
                    }
                }
                n if n == GraphicsMethod::CreateSurface as u32 => {
                    // args are: [signal_paddr, width, height, format, surface_paddr]
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        let return_value = match methods::create_surface(
                            incoming_message.args[1],
                            incoming_message.args[2],
                            incoming_message.args[3],
                        ) {
                            Ok(surface) => {
                                logger.log_fmt(format_args!(
                                    "Surface {}x{}, format {}",
                                    surface.width, surface.height, surface.format as u32
                                ));
                                let surface_paddr = incoming_message.args[4];
                                let mapped_page =
                                    map_memory(None, 0x1000, Some(surface_paddr & 0xffff_f000))
                                        .unwrap();
                                let mapped_addr = mapped_page + (surface_paddr & 0xfff);
                                let mapped_ptr = mapped_addr as *mut Surface;
                                unsafe { core::ptr::write_volatile(mapped_ptr, surface) }
                                unmap_memory(mapped_page, 0x1000).unwrap();
                                1
                            }
                            Err(_) => 0xffff_ffff,
                        };
                        respond(signal_ptr, return_value);
                    }
                }
                n if n == GraphicsMethod::SetScanout as u32 => {
                    // args are: [signal_paddr, output_id, surface_id, width, height]
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        let return_value = match methods::set_scanout(
                            incoming_message.args[1],
                            incoming_message.args[2],
                        ) {
                            Ok(Some(mode)) => {
                                // the surface lives in a different video mode
                                // than the one currently displayed
                                set_vbe_mode(mode.mode_number, &mut vm_regs, stack_top);
                                1
                            }
                            Ok(None) => 1,
                            Err(_) => 0xffff_ffff,
                        };
                        respond(signal_ptr, return_value);
                    }
                }
                n if n == GraphicsMethod::Present as u32 => {
                    // The surface is the linear framebuffer itself, so
                    // anything drawn to it is already on screen.
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        respond(signal_ptr, 1);
                    }
                }
                n if n >= GraphicsMethod::GetCapabilities as u32 => {
                    // Unsupported method from the modern API. These all carry
                    // a signal in the first arg, and the caller is blocked on
                    // it, so make sure it hears about the failure.
                    if let Some(signal_ptr) = map_signal(incoming_message.args[0]) {
                        respond(signal_ptr, 0xffff_ffff);
                    }
                }
                _ => (),
            }

            message_read = read_message_op(&mut incoming_message);
            append_io_op(message_queue, &message_read, Some(wake_set));
        }

        block_on_wake_set(wake_set, None);
    }
}

fn map_signal(signal_paddr: u32) -> Option<*mut u32> {
    let signal_offset = signal_paddr & 0xfff;
    if let Ok(signal_page) = map_memory(None, 0x1000, Some(signal_paddr & 0xfffff000)) {
        Some((signal_page + signal_offset) as *mut u32)
    } else {
        None
    }
}

/// Write the result of a request to the caller's signal, and wake it
fn respond(signal_ptr: *mut u32, value: u32) {
    unsafe {
        core::ptr::write_volatile(signal_ptr, value);
    }
    futex_wake(signal_ptr as u32, 1);
    unmap_signal(signal_ptr);
}

fn unmap_signal(signal_ptr: *mut u32) {
    let signal_addr = signal_ptr as u32;
    let signal_page = signal_addr & 0xfffff000;
    unmap_memory(signal_page, 0x1000).unwrap();
}

fn get_vbe_mode_info(mode: u16, info_paddr: u32, regs: &mut VMRegisters, stack_top: u32) {
    let mode_info = match self::vbe::get_vbe_mode_info(mode, regs, stack_top) {
        Ok(info) => info,
        Err(_) => return,
    };
    let info_offset = info_paddr & 0xfff;
    let info_page = map_memory(None, 0x1000, Some(info_paddr & 0xfffff000)).unwrap();
    let info_ptr = (info_page + info_offset) as *mut VbeModeInfo;
    unsafe {
        core::ptr::write_volatile(info_ptr, mode_info);
    }
}
