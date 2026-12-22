#![no_std]
#![no_main]

extern crate alloc;
extern crate idos_api;
extern crate idos_sdk;

mod controller;
mod driver;

use alloc::collections::VecDeque;
use core::sync::atomic::AtomicU32;

use controller::E1000Controller;
use driver::EthernetDriver;
use idos_api::{
    io::driver::DriverCommand,
    io::error::{IoError, IoResult},
    io::{
        sync::{close_sync, read_sync, write_sync},
        Handle, Message,
    },
    syscall::pci::PciDeviceQuery,
    syscall::{
        io::{
            create_message_queue_handle, open_irq_handle, register_dev, register_network_device,
        },
        memory::map_memory,
    },
};
use idos_sdk::exec::{self, Either};
use idos_sdk::log::SysLogger;

#[derive(Copy, Clone)]
struct PendingRead {
    buffer_ptr: *mut u8,
    buffer_len: usize,
    request_id: u32,
}

struct EthernetDevice {
    driver: EthernetDriver,
    next_instance: AtomicU32,
    /// Reads that arrived while no packet was available, oldest first.
    pending_reads: VecDeque<PendingRead>,
    log: SysLogger,
}

impl EthernetDevice {
    fn new(driver: EthernetDriver) -> Self {
        Self {
            driver,
            next_instance: AtomicU32::new(1),
            pending_reads: VecDeque::new(),
            log: SysLogger::new("E1000"),
        }
    }

    fn handle_request(&mut self, message: Message) -> Option<IoResult> {
        match DriverCommand::from_u32(message.message_type) {
            DriverCommand::OpenRaw => Some(self.open()),
            DriverCommand::Close => Some(self.close()),
            DriverCommand::Read => {
                let buffer_ptr = message.args[1] as *mut u8;
                let buffer_len = message.args[2] as usize;
                if self.pending_reads.is_empty() {
                    if let Some(response) = self.read(buffer_ptr, buffer_len) {
                        return Some(response);
                    }
                }
                self.pending_reads.push_back(PendingRead {
                    buffer_ptr,
                    buffer_len,
                    request_id: message.unique_id,
                });
                None
            }
            DriverCommand::Write => {
                let buffer_ptr = message.args[1] as *const u8;
                let buffer_len = message.args[2] as usize;
                Some(self.write(buffer_ptr, buffer_len))
            }
            _ => Some(Err(IoError::UnsupportedOperation)),
        }
    }

    fn handle_interrupt(&mut self) {
        if self.driver.get_interrupt_cause() == 0 {
            return;
        }
        while let Some(pending) = self.pending_reads.front().copied() {
            let Some(response) = self.read(pending.buffer_ptr, pending.buffer_len) else {
                break;
            };
            self.pending_reads.pop_front();
            send_response(pending.request_id, response);
        }
    }

    fn open(&mut self) -> IoResult {
        use core::sync::atomic::Ordering;
        let instance = self.next_instance.fetch_add(1, Ordering::SeqCst);
        Ok(instance)
    }

    fn close(&mut self) -> IoResult {
        Ok(1)
    }

    fn read(&mut self, buffer_ptr: *mut u8, buffer_len: usize) -> Option<IoResult> {
        let buffer = unsafe { core::slice::from_raw_parts_mut(buffer_ptr, buffer_len) };
        let rx_buffer = self.driver.get_next_rx_buffer()?;
        let read_len = rx_buffer.len().min(buffer.len());
        buffer[..read_len].copy_from_slice(&rx_buffer[..read_len]);
        self.driver.mark_current_rx_read();
        release_shared_buffer(buffer_ptr as u32, buffer_len);
        Some(Ok(read_len as u32))
    }

    fn write(&mut self, buffer_ptr: *const u8, buffer_len: usize) -> IoResult {
        let buffer = unsafe { core::slice::from_raw_parts(buffer_ptr, buffer_len) };
        let result = self.driver.tx(buffer) as u32;
        release_shared_buffer(buffer_ptr as u32, buffer_len);
        Ok(result)
    }
}

fn release_shared_buffer(addr: u32, len: usize) {
    let page_start = addr & 0xfffff000;
    let page_end = (addr + len as u32 + 0xfff) & 0xfffff000;
    let size = page_end - page_start;
    let _ = idos_api::syscall::memory::unmap_memory(page_start, size);
}

fn send_response(request_id: u32, result: IoResult) {
    idos_api::syscall::io::driver_io_complete(request_id, result);
}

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

    let bar0 = query.bar[0];
    let irq = query.irq;

    // Map MMIO region
    let mmio_vaddr = map_memory(None, 0x10000, Some(bar0)).unwrap();

    let controller = E1000Controller::new(mmio_vaddr);
    let mac = controller.get_mac_address();

    let eth = EthernetDriver::new(controller);
    let mut device = EthernetDevice::new(eth);

    // Register as device driver
    register_dev("ETH");

    // Register with network stack
    register_network_device("DEV:\\ETH", &mac);

    let interrupt_handle = open_irq_handle(irq);
    let messages_handle = create_message_queue_handle();

    exec::block_on(async {
        let mut interrupts = exec::irqs(interrupt_handle);
        let mut requests = exec::messages(messages_handle);

        // Signal ready
        let _ = write_sync(response_writer, &[0], 0);
        let _ = close_sync(response_writer);

        loop {
            match exec::select(interrupts.next(), requests.next()).await {
                Either::Left(Ok(_)) => {
                    device.handle_interrupt();
                    interrupts.ack();
                }
                Either::Right(Ok((_, message))) => {
                    if let Some(response) = device.handle_request(message) {
                        send_response(message.unique_id, response);
                    }
                }
                _ => return,
            }
        }
    });
}
