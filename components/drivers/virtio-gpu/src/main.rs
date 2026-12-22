#![no_std]
#![no_main]

use self::request::{
    convert_raw_message_to_request, ActiveRequest, DriverState, MappedSignal, SIGNAL_ERROR,
};
use idos_api::{
    graphics::methods::GraphicsMethod,
    io::{
        sync::{close_sync, read_sync, write_sync},
        Handle,
    },
    syscall::{
        io::{create_message_queue_handle, open_irq_handle},
        pci::PciDeviceQuery,
    },
};
use idos_sdk::exec::{self, Either};
use idos_sdk::log::SysLogger;
use virtio::features::VirtioPciCommonConfig;
use virtio::queue::Virtq;

extern crate alloc;
extern crate idos_api;
extern crate idos_sdk;

pub mod gpu;
pub mod request;
pub mod virtio;

/// How long the device may go without completing any part of a request.
const REQUEST_TIMEOUT_MS: u32 = 5000;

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
    if let Err(reason) = run(&query, response_writer, &mut logger) {
        logger.log(reason);
        logger.flush();
        // The kernel waits on this pipe whether or not the driver came up.
        let _ = write_sync(response_writer, &[1], 0);
        let _ = close_sync(response_writer);
    }
}

/// Bring the device up and serve requests. Only returns early, with the
/// reason, if the driver could not start.
fn run(
    query: &PciDeviceQuery,
    response_writer: Handle,
    logger: &mut SysLogger,
) -> Result<(), &'static str> {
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
            None => return Err("Failed to build VirtioConfig from PCI config"),
        };

    let common_config: &mut VirtioPciCommonConfig = virtio_config
        .common_config
        .as_mut_ref::<VirtioPciCommonConfig>();

    // request features: none in first window, only VERSION_1 in second window
    if !common_config.request_features(&[0u32, 1u32]) {
        return Err("Failed to negotiate features with Virtio device");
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

    let interrupt_handle = open_irq_handle(query.irq);
    let messages_handle = create_message_queue_handle();

    let mut driver_state = DriverState::new();

    if idos_api::graphics::register_graphics_driver().is_err() {
        return Err("Another graphics driver is already registered, exiting");
    }
    logger.log("driver now ready, waiting for commands");
    logger.flush();

    exec::block_on(async {
        let mut interrupts = exec::irqs(interrupt_handle);
        let mut requests = exec::messages(messages_handle);

        // Signal ready
        let _ = write_sync(response_writer, &[0], 0);
        let _ = close_sync(response_writer);

        let mut device_failed = false;

        // Requests are sent to the device one at a time. Anything that
        // arrives while a request is in flight waits in the message queue.
        loop {
            let message = match exec::select(interrupts.next(), requests.next()).await {
                Either::Left(Ok(_)) => {
                    // nothing is in flight, but the line may be shared and
                    // still has to be acknowledged
                    service_interrupt(isr_ptr, &mut command_queue, logger, None);
                    interrupts.ack();
                    continue;
                }
                Either::Right(Ok((_, message))) => message,
                _ => return,
            };

            // Legacy VBE messages (below 0x100) don't carry a signal in
            // args[0], so it must not be treated as an address to write to
            if message.message_type < GraphicsMethod::GetCapabilities as u32 {
                continue;
            }
            let Ok(signal) = MappedSignal::at_paddr(message.args[0]) else {
                logger.log("Failed to map signal page");
                continue;
            };
            if device_failed {
                signal.write(SIGNAL_ERROR);
                continue;
            }
            let Ok(request) = convert_raw_message_to_request(&message) else {
                // use the signal to send back an error code
                signal.write(SIGNAL_ERROR);
                continue;
            };

            let sent = request.send_to_device(&mut command_arena, &mut command_queue, &driver_state);
            let tokens = match sent {
                Ok(tokens) => tokens,
                Err(err) => {
                    logger.log_fmt(format_args!("Request failed: {:?}", err));
                    signal.write(SIGNAL_ERROR);
                    command_arena.reset();
                    continue;
                }
            };

            let mut active = ActiveRequest::new(request, signal, tokens);
            if !active.is_complete() {
                command_queue.notify();
            }
            while !active.is_complete() && !device_failed {
                let answer = exec::select(interrupts.next(), exec::sleep(REQUEST_TIMEOUT_MS));
                match answer.await {
                    Either::Left(Ok(_)) => {
                        service_interrupt(isr_ptr, &mut command_queue, logger, Some(&mut active));
                        interrupts.ack();
                    }
                    Either::Left(Err(_)) => return,
                    Either::Right(()) => device_failed = true,
                }
            }
            if device_failed {
                // The device can still write its answer into the arena at
                // any time, so nothing more can safely be sent to it.
                logger.log("Device did not answer a request, failing all further requests");
                active.signal.write(SIGNAL_ERROR);
                continue;
            }
            active.respond(&mut driver_state);

            // reset the arena, but REALLY we need to replace it
            // with an ACTUAL arena, not this bump allocator mess
            command_arena.reset();
        }
    });
    Ok(())
}

fn service_interrupt(
    isr_ptr: *const u8,
    command_queue: &mut Virtq<16>,
    logger: &mut SysLogger,
    mut active: Option<&mut ActiveRequest>,
) {
    // check isr to see the reason. Reading the register also clears it
    let isr = unsafe { core::ptr::read_volatile(isr_ptr) };
    if isr & 0x1 != 0 {
        // command queue has been updated
        while let Some(completion) = command_queue.check_used() {
            if let Some(active) = active.as_mut() {
                active.token_complete(completion.token);
            }
        }
    }
    if isr & 0x2 != 0 {
        logger.log("Device config changed");
    }
    // if neither bit was set, it was possibly caused by another PCI
    // device sharing the line
}
