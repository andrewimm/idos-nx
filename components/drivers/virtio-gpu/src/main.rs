#![no_std]
#![no_main]

use idos_api::{
    io::{
        sync::{close_sync, read_sync},
        Handle,
    },
    syscall::{memory::map_dma_memory, pci::PciDeviceQuery},
};
use idos_sdk::log::SysLogger;

extern crate idos_api;
extern crate idos_sdk;

pub mod gpu;
pub mod virtio;

#[no_mangle]
pub extern "C" fn main() {
    let args_reader = Handle::new(0);
    let response_writer = Handle::new(1);

    // Read PciDeviceQuery from args pipe
    let mut query = PciDeviceQuery::new(0, 0);
    let query_bytes = unsafe {
        core::slice::from_raw_parts_mut(
            &mut query as *mut PciDeviceQuery as *mut u8,
            core::mem::size_of::<PciDeviceQuery>(),
        )
    };
    let _ = read_sync(args_reader, query_bytes, 0);
    let _ = close_sync(args_reader);

    let mut logger = SysLogger::new("VIRTGPU");

    let mut config_iter = self::virtio::transport::config_iterator(
        query.bus,
        query.device,
        query.function,
        query.bar,
    );
    let mut virtio_config =
        self::virtio::device::VirtioConfig::from_config_iterator(&mut config_iter)
            .expect("Failed to build VirtioConfig from PCI config");

    let common_config = virtio_config
        .common_config
        .as_mut_ref::<self::virtio::features::VirtioPciCommonConfig>();

    // request features: none in first window, only VERSION_1 in second window
    if !common_config.request_features(&[0u32, 1u32]) {
        logger.log("Failed to negotiate features with Virtio device");
        logger.flush();
        return;
    }
    let mut command_queue = common_config.create_queue::<16>(0);
    // do not trigger interrupts
    command_queue.set_avail_flags(1);
    common_config.send_driver_ok();

    // set the address for the notify doorbell register
    let notify_base_addr = virtio_config.notify_config.as_mut_ref::<u16>() as *mut u16 as u32;
    let offset = virtio_config.notify_off_multiplier * (common_config.queue_notify_off as u32);
    let notify_addr = notify_base_addr + offset;
    command_queue.set_notify_addr(notify_addr as *mut u16);

    let isr_ptr = virtio_config.isr_config.as_ref::<u8>() as *const u8;

    // Now that we have a virtio queue, we can actually send commands to the gpu
    let mut command_arena = self::virtio::arena::VirtioArena::new(0x1000);

    let scanout_id = 0;
    let scanout_0 = unsafe {
        let (token, response_ptr) =
            self::gpu::commands::get_display_info(&mut command_arena, &mut command_queue).unwrap();
        command_queue.notify();

        loop {
            let isr = core::ptr::read_volatile(isr_ptr);
            if let Some(completion) = command_queue.check_used() {
                if completion.token.id == token.id {
                    break;
                }
            }
        }

        let response = core::ptr::read(response_ptr);
        if response.ctrl_hdr.cmd_type != self::gpu::protocol::RESPONSE_OK_DISPLAY_INFO {
            logger.log("ERROR IN GET DISPLAY INFO");
            logger.flush();
            return;
        } else {
            let scanout_0 = response.pmodes[0];
            logger.log_fmt(format_args!(
                "Scanout 0: {}x{}",
                scanout_0.rect.width, scanout_0.rect.height
            ));
            scanout_0
        }
    };

    let resource_id = 1u32;
    // framebuffer backing: w * h * 4 bytes of dma contiguous memory
    let width = scanout_0.rect.width;
    let height = scanout_0.rect.height;
    let fb_len = width * height * 4;
    let (fb_vaddr, fb_paddr) = map_dma_memory(fb_len).unwrap();
    unsafe {
        core::ptr::write_bytes(fb_vaddr as *mut u8, 0, fb_len as usize);

        let (token, response_ptr) = self::gpu::commands::resource_create_2d(
            &mut command_arena,
            &mut command_queue,
            resource_id,
            width,
            height,
            self::gpu::protocol::FORMAT_B8G8R8A8,
        )
        .unwrap();

        command_queue.notify();

        loop {
            let isr = core::ptr::read_volatile(isr_ptr);
            if let Some(completion) = command_queue.check_used() {
                if completion.token.id == token.id {
                    break;
                }
            }
        }

        let response = core::ptr::read(response_ptr);
        if response.cmd_type != self::gpu::protocol::RESPONSE_OK_NODATA {
            logger.log("ERROR IN RESOURCE CREATE 2D");
            logger.flush();
            return;
        }
    }

    unsafe {
        let (token, response_ptr) = self::gpu::commands::attach_backing(
            &mut command_arena,
            &mut command_queue,
            resource_id,
            fb_paddr,
            fb_len,
        )
        .unwrap();

        command_queue.notify();

        loop {
            let isr = core::ptr::read_volatile(isr_ptr);
            if let Some(completion) = command_queue.check_used() {
                if completion.token.id == token.id {
                    break;
                }
            }
        }

        let response = core::ptr::read(response_ptr);
        if response.cmd_type != self::gpu::protocol::RESPONSE_OK_NODATA {
            logger.log("ERROR IN ATTACH BACKING");
            logger.flush();
            return;
        }
    }

    unsafe {
        let (token, response_ptr) = self::gpu::commands::set_scanout(
            &mut command_arena,
            &mut command_queue,
            resource_id,
            scanout_id,
            width,
            height,
        )
        .unwrap();

        command_queue.notify();

        loop {
            let isr = core::ptr::read_volatile(isr_ptr);
            if let Some(completion) = command_queue.check_used() {
                if completion.token.id == token.id {
                    break;
                }
            }
        }

        let response = core::ptr::read(response_ptr);
        if response.cmd_type != self::gpu::protocol::RESPONSE_OK_NODATA {
            logger.log("ERROR IN SET SCANOUT");
            logger.flush();
            return;
        }
    }

    unsafe {
        let px = fb_vaddr as *mut u32;
        for y in 0..height {
            for x in 0..width {
                let c: u32 = if (x ^ y) & 0x10 != 0 {
                    0x00ff00ff
                } else {
                    0x00202020
                };
                core::ptr::write_volatile(px.add((y * width + x) as usize), c);
            }
        }

        let (transfer_token, transfer_response_ptr) = self::gpu::commands::transfer_to_host_2d(
            &mut command_arena,
            &mut command_queue,
            resource_id,
            width,
            height,
        )
        .unwrap();
        let (flush_token, flush_response_ptr) = self::gpu::commands::resource_flush(
            &mut command_arena,
            &mut command_queue,
            resource_id,
            width,
            height,
        )
        .unwrap();

        command_queue.notify();

        loop {
            let isr = core::ptr::read_volatile(isr_ptr);
            if let Some(completion) = command_queue.check_used() {
                if completion.token.id == flush_token.id {
                    break;
                }
            }
        }
    }

    /*
    let mut config_builder = self::virtio_old::VirtioConfigBuilder::new();
    let config_iter = self::pci::VirtioConfigIterator::new(query.bus, query.device, query.function);
    for config in config_iter {
        match config {
            self::pci::VirtioConfig::Common {
                bar,
                offset,
                length,
            } => {
                config_builder.common_config = Some(self::virtio_old::MmioRegionConfig {
                    bar,
                    offset,
                    length,
                })
            }
            self::pci::VirtioConfig::Notify {
                bar,
                offset,
                length,
                off_multiplier,
            } => {
                config_builder.notify_config = Some(self::virtio_old::MmioRegionConfig {
                    bar,
                    offset,
                    length,
                });
                config_builder.notify_off_multiplier = off_multiplier;
            }
            self::pci::VirtioConfig::Isr {
                bar,
                offset,
                length,
            } => {
                logger.log_fmt(format_args!(
                    "ISR CONFIG: {:08X} {:08X} {:08X}",
                    bar, offset, length
                ));
                config_builder.isr_config = Some(self::virtio_old::MmioRegionConfig {
                    bar,
                    offset,
                    length,
                });
            }
            self::pci::VirtioConfig::Device {
                bar,
                offset,
                length,
            } => {
                config_builder.device_config = Some(self::virtio_old::MmioRegionConfig {
                    bar,
                    offset,
                    length,
                });
            }
            self::pci::VirtioConfig::Pci { .. } => {}
            self::pci::VirtioConfig::None => {}
        }
    }

    let mut virtio_config = match VirtioConfig::from_builder(config_builder, &query.bar) {
        Some(config) => config,
        None => {
            logger.log("Failed to build VirtioConfig from PCI BARs");
            logger.flush();
            return;
        }
    };
    let common_config = virtio_config
        .common_config
        .as_mut_ref::<VirtioPciCommonConfig>();

    // request features: none in first window, only VERSION_1 in second window
    let mut virtq = common_config.handshake(&[0u32, 1u32]);

    // set the address for the notify doorbell register
    let notify_base_addr = virtio_config.notify_config.as_mut_ref::<u16>() as *mut u16 as u32;
    let offset = virtio_config.notify_off_multiplier * (common_config.queue_notify_off as u32);
    let notify_addr = notify_base_addr + offset;
    virtq.set_notify_addr(notify_addr as *mut u16);

    let isr_ptr = virtio_config.isr_config.as_ref::<u8>() as *const u8;
    logger.log_fmt(format_args!("ISR MAPPED TO {:#08X}", isr_ptr as u32));

    // now that we have a virtio queue, we can actually send commands to the gpu

    let mut command_arena = self::virtio_old::VirtioArena::new(0x1000);

    unsafe {
        let scanout_id = 0;
        let scanout_0 =
            match self::virtio_old::get_display_info(&mut command_arena, &mut virtq, isr_ptr) {
                Ok(scanouts) => scanouts[0],
                Err(_) => {
                    logger.log("Failed to get display info");
                    logger.flush();
                    return;
                }
            };

        let resource_id = 1u32;
        // framebuffer backing: w * h * 4 bytes of dma contiguous memory
        let width = scanout_0.rect.width;
        let height = scanout_0.rect.height;
        let fb_len = width * height * 4;
        let (fb_vaddr, fb_paddr) = map_dma_memory(fb_len).unwrap();
        write_bytes(fb_vaddr as *mut u8, 0, fb_len as usize);

        logger.log("ZZZ");
        logger.flush();

        self::virtio_old::resource_create_2d(
            &mut command_arena,
            &mut virtq,
            isr_ptr,
            resource_id,
            width,
            height,
        )
        .unwrap();

        self::virtio_old::attach_backing(
            &mut command_arena,
            &mut virtq,
            isr_ptr,
            resource_id,
            fb_paddr,
            fb_len,
        );

        logger.log("BBB");
        logger.flush();

        self::virtio_old::set_scanout(
            &mut command_arena,
            &mut virtq,
            isr_ptr,
            resource_id,
            scanout_id,
            width,
            height,
        )
        .unwrap();

        logger.log("CCC");
        logger.flush();

        let px = fb_vaddr as *mut u32;
        for y in 0..height {
            for x in 0..width {
                let c: u32 = if (x ^ y) & 0x10 != 0 {
                    0x00ff00ff
                } else {
                    0x00202020
                };
                core::ptr::write_volatile(px.add((y * width + x) as usize), c);
            }
        }

        self::virtio_old::transfer_to_host_2d(
            &mut command_arena,
            &mut virtq,
            isr_ptr,
            resource_id,
            width,
            height,
        )
        .unwrap();

        logger.log("DDD");
        logger.flush();

        self::virtio_old::resource_flush(
            &mut command_arena,
            &mut virtq,
            isr_ptr,
            resource_id,
            width,
            height,
        )
        .unwrap();

        logger.log("EEE");
    }

    */

    logger.flush();
    loop {}

    logger.flush();
}
