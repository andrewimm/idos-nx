#![no_std]
#![no_main]

use self::request::{
    convert_raw_message_to_request, ActiveRequest, DriverState, MappedSignal, PendingRequest,
    SIGNAL_ERROR,
};
use alloc::collections::VecDeque;
use idos_api::{
    graphics::methods::GraphicsMethod,
    io::{
        read_message_op,
        sync::{close_sync, read_sync, write_sync},
        AsyncOp, Handle, Message, ASYNC_OP_READ,
    },
    syscall::{
        io::{
            append_io_op, block_on_wake_set, create_message_queue_handle, create_wake_set,
            open_irq_handle,
        },
        pci::PciDeviceQuery,
    },
};
use idos_sdk::log::SysLogger;
use virtio::features::VirtioPciCommonConfig;

extern crate alloc;
extern crate idos_api;
extern crate idos_sdk;

pub mod gpu;
pub mod request;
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
    logger.log("Initializing... searching config space");

    let mut config_iter = self::virtio::transport::config_iterator(
        query.bus,
        query.device,
        query.function,
        query.bar,
    );
    let mut virtio_config =
        match self::virtio::device::VirtioConfig::from_config_iterator(&mut config_iter) {
            Some(config) => config,
            None => {
                logger.log("Failed to build VirtioConfig from PCI config");
                logger.flush();
                return;
            }
        };

    let common_config: &mut VirtioPciCommonConfig = virtio_config
        .common_config
        .as_mut_ref::<VirtioPciCommonConfig>();

    // request features: none in first window, only VERSION_1 in second window
    if !common_config.request_features(&[0u32, 1u32]) {
        logger.log("Failed to negotiate features with Virtio device");
        logger.flush();
        return;
    }
    let mut command_queue = common_config.create_queue::<16>(0);
    // optional: set flags here
    command_queue.set_avail_flags(0);
    common_config.send_driver_ok();

    // set the address for the notify doorbell register
    let notify_base_addr = virtio_config.notify_config.as_mut_ref::<u16>() as *mut u16 as u32;
    let offset = virtio_config.notify_off_multiplier * (common_config.queue_notify_off as u32);
    let notify_addr = notify_base_addr + offset;
    command_queue.set_notify_addr(notify_addr as *mut u16);

    let isr_ptr = virtio_config.isr_config.as_ref::<u8>() as *const u8;

    // Now that we have a virtio queue, we can actually send commands to the gpu
    let mut command_arena = self::virtio::arena::VirtioArena::new(0x1000);

    // set up message queue and interrupt handler
    let wake_set = create_wake_set();
    let interrupt_handle = open_irq_handle(query.irq);
    let messages_handle = create_message_queue_handle();

    let mut incoming_message = Message::empty();
    let mut interrupt_ready: [u8; 1] = [0; 1];

    let mut message_read = read_message_op(&mut incoming_message);
    append_io_op(messages_handle, &message_read, Some(wake_set));
    let mut interrupt_read = AsyncOp::new(ASYNC_OP_READ, interrupt_ready.as_mut_ptr() as u32, 1, 0);
    append_io_op(interrupt_handle, &interrupt_read, Some(wake_set));

    // Requests are sent to the device one at a time. Anything that arrives
    // while a request is in flight waits in the pending queue.
    let mut pending_requests: VecDeque<PendingRequest> = VecDeque::new();
    let mut active_request: Option<ActiveRequest> = None;
    let mut driver_state = DriverState::new();

    if idos_api::graphics::register_graphics_driver().is_err() {
        logger.log("Another graphics driver is already registered, exiting");
        logger.flush();
        return;
    }
    logger.log("driver now ready, waiting for commands");
    logger.flush();

    // Signal ready
    let _ = write_sync(response_writer, &[0], 0);
    let _ = close_sync(response_writer);
    loop {
        let mut should_block = true;
        if interrupt_read.is_complete() {
            should_block = false;
            // check isr to see the reason. Reading the register also clears it
            let isr = unsafe { core::ptr::read_volatile(isr_ptr) };
            if isr & 0x1 != 0 {
                // command queue has been updated
                while let Some(completion) = command_queue.check_used() {
                    let Some(active) = active_request.as_mut() else {
                        continue;
                    };
                    if !active.token_complete(completion.token) {
                        continue;
                    }
                    if active.is_complete() {
                        active.respond(&mut driver_state);
                        active_request = None;

                        // reset the arena, but REALLY we need to replace it
                        // with an ACTUAL arena, not this bump allocator mess
                        command_arena.reset();
                    }
                }
            }
            if isr & 0x2 != 0 {
                logger.log("Device config changed");
            }
            // if neither bit was set, it was possibly caused by another PCI
            // device sharing the line

            // acknowledge the interrupt so that it can fire again
            let _ = write_sync(interrupt_handle, &[], 0);

            interrupt_read = AsyncOp::new(ASYNC_OP_READ, interrupt_ready.as_mut_ptr() as u32, 1, 0);
            append_io_op(interrupt_handle, &interrupt_read, Some(wake_set));
        }

        if message_read.is_complete() {
            should_block = false;
            'process_message: {
                // Legacy VBE messages (below 0x100) don't carry a signal in
                // args[0], so it must not be treated as an address to write to
                if incoming_message.message_type < GraphicsMethod::GetCapabilities as u32 {
                    break 'process_message;
                }
                let Ok(signal) = MappedSignal::at_paddr(incoming_message.args[0]) else {
                    logger.log("Failed to map signal page");
                    break 'process_message;
                };
                let Ok(request) = convert_raw_message_to_request(&incoming_message) else {
                    // use the signal to send back an error code
                    signal.write(SIGNAL_ERROR);
                    break 'process_message;
                };

                pending_requests.push_back(PendingRequest { request, signal });
            }

            message_read = read_message_op(&mut incoming_message);
            append_io_op(messages_handle, &message_read, Some(wake_set));
        }

        // If the device is idle, start on the next request. Some requests
        // fail validation or need nothing from the device; those are answered
        // immediately, so keep going until one is actually in flight.
        while active_request.is_none() {
            let Some(PendingRequest { request, signal }) = pending_requests.pop_front() else {
                break;
            };
            let tokens =
                match request.send_to_device(&mut command_arena, &mut command_queue, &driver_state)
                {
                    Ok(tokens) => tokens,
                    Err(err) => {
                        logger.log_fmt(format_args!("Request failed: {:?}", err));
                        signal.write(SIGNAL_ERROR);
                        command_arena.reset();
                        continue;
                    }
                };

            let active = ActiveRequest::new(request, signal, tokens);
            if active.is_complete() {
                // nothing was sent to the device
                active.respond(&mut driver_state);
                command_arena.reset();
            } else {
                command_queue.notify();
                active_request = Some(active);
            }
        }

        if should_block {
            block_on_wake_set(wake_set, None);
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
}
