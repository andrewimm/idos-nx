use super::{AsyncOpQueue, IOProvider, OpIdGenerator, UnmappedAsyncOp};
use crate::{
    io::{
        async_io::{AsyncOpID, ASYNC_OP_READ},
        handle::Handle,
    },
    memory::{
        address::{PhysicalAddress, VirtualAddress},
        virt::scratch::UnmappedPage,
    },
    task::{
        id::TaskID, map::get_task, messaging::MessagePacket, paging::get_current_physical_address,
        switching::get_current_id,
    },
};
use alloc::collections::BTreeMap;
use idos_api::io::error::IoError;
use idos_api::io::AsyncOp;
use idos_api::ipc::Message;
use spin::RwLock;

/// Inner contents of the handle used to read IPC messages.
pub struct MessageIOProvider {
    task_id: TaskID,
    id_gen: OpIdGenerator,
    pending_ops: RwLock<BTreeMap<AsyncOpID, UnmappedAsyncOp>>,
}

impl MessageIOProvider {
    pub fn for_task(task_id: TaskID) -> Self {
        Self {
            task_id,
            id_gen: OpIdGenerator::new(),
            pending_ops: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn pop_message(&self) -> Option<MessagePacket> {
        let current_ticks = 0;
        let task_lock = get_task(self.task_id)?;
        let (first_message, _has_more) = {
            let mut task_guard = task_lock.write();
            task_guard.message_queue.read(current_ticks)
        };
        first_message
    }

    /// Pair queued messages with pending read ops until one of them runs out.
    pub fn check_messages(&self) {
        loop {
            // Senders on other CPUs run this concurrently with each other and
            // with the receiver adding an op. A message must only be taken
            // off the queue together with the op that will receive it;
            // otherwise two senders can pop two messages for one op and the
            // second message is lost.
            let (op, packet) = {
                let mut pending = self.pending_ops.write();
                let Some(entry) = pending.first_entry() else {
                    return;
                };
                let Some(packet) = self.pop_message() else {
                    return;
                };
                (entry.remove(), packet)
            };
            let (sender, message) = packet.open();
            Self::copy_message(op.args[0], op.args[1], message);
            op.complete(sender.into());
        }
    }

    /// Write a message to the buffer recorded by `add_op`: the physical
    /// address of its first byte, and the frame holding its last byte.
    pub fn copy_message(first_paddr: u32, last_frame: u32, message: Message) {
        let bytes = unsafe {
            core::slice::from_raw_parts(
                &message as *const Message as *const u8,
                core::mem::size_of::<Message>(),
            )
        };
        let offset = (first_paddr & 0xfff) as usize;
        let in_first_frame = bytes.len().min(0x1000 - offset);
        Self::copy_to_frame(first_paddr & 0xfffff000, offset, &bytes[..in_first_frame]);
        Self::copy_to_frame(last_frame, 0, &bytes[in_first_frame..]);
    }

    fn copy_to_frame(frame: u32, offset: usize, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let page = UnmappedPage::map(PhysicalAddress::new(frame));
        unsafe {
            let ptr = page.virtual_address().as_ptr_mut::<u8>().add(offset);
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        }
    }
}

impl IOProvider for MessageIOProvider {
    fn add_op(
        &self,
        provider_index: u32,
        op: &AsyncOp,
        args: [u32; 3],
        wake_set: Option<Handle>,
    ) -> AsyncOpID {
        let id = self.id_gen.next_id();
        let mut unmapped =
            UnmappedAsyncOp::from_op(op, args, wake_set.map(|handle| (get_current_id(), handle)));

        if op.op_code & 0xffff == ASYNC_OP_READ {
            // The message is written when one arrives, which can be from
            // another task, so the buffer is recorded as the frames behind
            // it. A message is smaller than a page and can lie across two.
            let last_byte = args[0].wrapping_add(core::mem::size_of::<Message>() as u32 - 1);
            let frames = get_current_physical_address(VirtualAddress::new(args[0]))
                .zip(get_current_physical_address(VirtualAddress::new(last_byte)));
            let Some((first, last)) = frames else {
                unmapped.complete(Into::<u32>::into(IoError::InvalidArgument) | 0x80000000);
                return id;
            };
            unmapped.args[0] = first.as_u32();
            unmapped.args[1] = last.as_u32() & 0xfffff000;
            self.pending_ops.write().insert(id, unmapped);
            self.check_messages();
            return id;
        }

        self.pending_ops.write().insert(id, unmapped);

        match self.run_op(provider_index, id) {
            Some(result) => {
                let unmapped = self.remove_op(id);
                let return_value = match result {
                    Ok(inner) => inner & 0x7fffffff,
                    Err(inner) => Into::<u32>::into(inner) | 0x80000000,
                };
                if let Some(unmapped) = unmapped {
                    unmapped.complete(return_value);
                }
            }
            None => (),
        }
        id
    }

    fn get_op(&self, id: AsyncOpID) -> Option<UnmappedAsyncOp> {
        self.pending_ops.read().get(&id).cloned()
    }

    fn remove_op(&self, id: AsyncOpID) -> Option<UnmappedAsyncOp> {
        self.pending_ops.write().remove(&id)
    }
}

#[cfg(test)]
mod tests {
    use crate::io::async_io::ASYNC_OP_READ;
    use crate::task::actions::handle::open_message_queue;
    use crate::task::actions::io::{close_sync, io_sync};
    use crate::task::actions::memory::{map_memory, unmap_memory};
    use crate::task::actions::send_message;
    use crate::task::memory::MemoryBacking;
    use crate::task::switching::get_current_id;
    use idos_api::ipc::Message;

    /// Receive a message into a buffer that starts `before_boundary` bytes
    /// ahead of a page boundary
    fn receive_at(before_boundary: u32) {
        let size = core::mem::size_of::<Message>() as u32;
        let region = map_memory(None, 0x2000, MemoryBacking::FreeMemory).unwrap();
        let buffer = region + 0x1000 - before_boundary;
        let sent = Message {
            message_type: 0x1234,
            unique_id: 0x5678,
            args: [1, 2, 3, 4, 5, 6],
        };
        let messages = open_message_queue();
        send_message(get_current_id(), sent, 0xffffffff);
        io_sync(messages, ASYNC_OP_READ, buffer.as_u32(), size, 0).unwrap();
        let received = unsafe { core::ptr::read(buffer.as_ptr::<Message>()) };
        assert_eq!(received, sent);
        unmap_memory(region, 0x2000).unwrap();
    }

    #[test_case]
    fn message_buffer_across_two_pages() {
        receive_at(12);
    }

    #[test_case]
    fn message_buffer_ending_on_page_boundary() {
        receive_at(core::mem::size_of::<Message>() as u32);
    }

    #[test_case]
    fn message_read_into_unmapped_memory_fails() {
        let size = core::mem::size_of::<Message>() as u32;
        let messages = open_message_queue();
        assert!(io_sync(messages, ASYNC_OP_READ, 0x7000_0000, size, 0).is_err());
    }

    #[test_case]
    fn message_queue_close_does_not_need_a_buffer() {
        let _ = close_sync(open_message_queue());
    }
}
