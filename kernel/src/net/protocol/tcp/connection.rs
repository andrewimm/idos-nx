use alloc::collections::VecDeque;
use alloc::vec::Vec;
use idos_api::io::error::{IoError, IoResult};

use crate::io::async_io::IOType;
use crate::io::provider::socket::SocketIOProvider;
use crate::io::provider::IOProvider;
use crate::memory::address::VirtualAddress;
use crate::memory::user_buffer::UserBuffer;
use crate::net::resident::net_respond;
use crate::net::socket::listen::complete_op;
use crate::net::socket::AsyncCallback;
use crate::task::map::get_task;

use super::super::super::socket::{port::SocketPort, SocketId};
use super::super::ipv4::Ipv4Address;
use super::header::TcpHeader;

#[derive(Clone, Copy)]
pub enum TcpState {
    /// Outbound connection is being established
    SynSent,
    /// Inbound connection is being established
    SynReceived,
    /// Connection is established and ready for data transfer
    Established,
    /// Received a FIN packet, waiting for ACK
    LastAck,
}

/// The TCPAction enum encodes a number of actions that should be performed
/// when a TCP packet is received. Because TCP is basically a state machine,
/// there are a number of cases where a received packet triggers some new
/// behavior beyond the core send/receive loop
pub enum TcpAction {
    /// Send the packet to be read from the socket
    Enqueue,
    /// Throw away the packet, ie in case of a duplicate
    Discard,
    /// Close the socket without sending anything
    Close,
    /// Send a RST packet and close the connection
    Reset,
    /// Send a FIN/ACK to close
    FinAck,
    /// Mark the connection as established
    Connect,
    ConnectAck,
}

struct PendingRead {
    buffer: UserBuffer,
    callback: AsyncCallback,
}

struct PendingWrite {
    /// The sequence number at which this write is fully acknowledged
    end_sequence: u32,
    /// Total bytes written (for the callback return value)
    total_len: u32,
    callback: AsyncCallback,
}

pub struct TcpConnection {
    own_id: SocketId,
    local_address: Ipv4Address,
    local_port: SocketPort,
    remote_address: Ipv4Address,
    remote_port: SocketPort,
    state: TcpState,
    pub last_sequence_sent: u32,
    pub last_sequence_received: u32,

    on_connect: Option<(AsyncCallback, bool)>,
    pending_reads: VecDeque<PendingRead>,
    pending_writes: VecDeque<PendingWrite>,
    available_data: Vec<u8>,
}

impl TcpConnection {
    pub fn new(
        own_id: SocketId,
        local_port: SocketPort,
        remote_address: Ipv4Address,
        remote_port: SocketPort,
        is_outbound: bool,
        on_connect: Option<(AsyncCallback, bool)>,
    ) -> Self {
        Self {
            own_id,
            local_address: Ipv4Address([0, 0, 0, 0]),
            local_port,
            remote_address,
            remote_port,
            state: if is_outbound {
                TcpState::SynSent
            } else {
                TcpState::SynReceived
            },
            last_sequence_sent: 0,
            last_sequence_received: 0,
            on_connect,
            pending_reads: VecDeque::new(),
            pending_writes: VecDeque::new(),
            available_data: Vec::new(),
        }
    }

    pub fn handle_packet(
        &mut self,
        local_addr: Ipv4Address,
        remote_addr: Ipv4Address,
        header: &TcpHeader,
        data: &[u8],
    ) {
        let action = self.action_for_tcp_packet(header);
        let packet_to_send = match action {
            TcpAction::Close => {
                // Complete any pending reads with Ok(0) to unblock waiting tasks
                while let Some(read) = self.pending_reads.pop_front() {
                    complete_op(read.callback, Ok(0));
                }
                while let Some(write) = self.pending_writes.pop_front() {
                    complete_op(write.callback, Err(IoError::OperationFailed));
                }
                // TODO: the socket connection needs to be cleaned up
                None
            }
            TcpAction::Connect | TcpAction::ConnectAck => {
                self.state = TcpState::Established;
                self.local_address = local_addr;
                self.remote_address = remote_addr;
                self.last_sequence_sent += 1;
                if let TcpAction::ConnectAck = action {
                    // SYN-ACK received: the remote's SYN consumed a sequence
                    // number, so next expected byte is ISN + 1
                    self.last_sequence_received = u32::from_be(header.sequence_number) + 1;
                } else {
                    // Pure ACK completing handshake: doesn't consume a sequence
                    // number, next data byte is at this sequence number
                    self.last_sequence_received = u32::from_be(header.sequence_number);
                }
                if let Some((callback, should_create_provider)) = self.on_connect.take() {
                    if should_create_provider {
                        let provider = SocketIOProvider::create_tcp();
                        provider.bind_to(*self.own_id);
                        let task_lock = match get_task(callback.0) {
                            Some(task) => task,
                            None => return,
                        };
                        let mut task_guard = task_lock.write();
                        let io_index = task_guard.async_io_table.add_io(IOType::Socket(provider));
                        let new_handle = task_guard.open_handles.insert(io_index);
                        drop(task_guard);
                        complete_op(callback, Ok(*new_handle as u32));
                    } else {
                        complete_op(callback, Ok(*self.own_id));
                    }
                }
                if let TcpAction::ConnectAck = action {
                    // If we established the connection, we need to send an ACK
                    Some(TcpHeader::create_packet(
                        local_addr,
                        self.local_port,
                        remote_addr,
                        self.remote_port,
                        self.last_sequence_sent,
                        u32::from_be(header.sequence_number) + 1,
                        TcpHeader::FLAG_ACK,
                        &[],
                    ))
                } else {
                    None
                }
            }
            TcpAction::Discard => None,
            TcpAction::Enqueue => {
                // Process ACK for any pending writes
                if header.is_ack() {
                    self.process_ack(u32::from_be(header.ack_number));
                }
                if data.is_empty() {
                    // Pure ACK — nothing to enqueue, don't respond
                    return;
                }
                // Check sequence number — discard duplicates and out-of-order packets
                let actual_seq = u32::from_be(header.sequence_number);
                if actual_seq != self.last_sequence_received {
                    // Re-ACK with what we have so the remote knows where we are
                    let ack = TcpHeader::create_packet(
                        local_addr,
                        self.local_port,
                        remote_addr,
                        self.remote_port,
                        self.last_sequence_sent,
                        self.last_sequence_received,
                        TcpHeader::FLAG_ACK,
                        &[],
                    );
                    net_respond(remote_addr, ack);
                    return;
                }
                self.deliver(data);

                self.last_sequence_received = u32::from_be(header.sequence_number) + data.len() as u32;

                Some(TcpHeader::create_packet(
                    local_addr,
                    self.local_port,
                    remote_addr,
                    self.remote_port,
                    self.last_sequence_sent,
                    self.last_sequence_received,
                    TcpHeader::FLAG_ACK,
                    &[],
                ))
            }
            TcpAction::FinAck => {
                // Process ACK for any pending writes
                if header.is_ack() {
                    self.process_ack(u32::from_be(header.ack_number));
                }
                // Deliver any data payload that came with the FIN
                if !data.is_empty() {
                    let actual_seq = u32::from_be(header.sequence_number);
                    if actual_seq != self.last_sequence_received {
                        // Out-of-order FIN+data — discard data but still process the FIN below
                    } else {
                        self.deliver(data);
                        self.last_sequence_received = u32::from_be(header.sequence_number) + data.len() as u32;
                    }
                }

                self.state = TcpState::LastAck;
                // Complete any remaining pending reads with Ok(0) to signal EOF
                while let Some(read) = self.pending_reads.pop_front() {
                    complete_op(read.callback, Ok(0));
                }
                Some(TcpHeader::create_packet(
                    local_addr,
                    self.local_port,
                    remote_addr,
                    self.remote_port,
                    self.last_sequence_sent,
                    self.last_sequence_received + 1,
                    TcpHeader::FLAG_FIN | TcpHeader::FLAG_ACK,
                    &[],
                ))
            }
            TcpAction::Reset => {
                Some(TcpHeader::create_packet(
                    local_addr,
                    self.local_port,
                    remote_addr,
                    self.remote_port,
                    self.last_sequence_sent,
                    u32::from_be(header.sequence_number) + 1,
                    TcpHeader::FLAG_RST | TcpHeader::FLAG_ACK,
                    &[],
                ))
            }
        };

        if let Some(packet) = packet_to_send {
            net_respond(remote_addr, packet);
        }
    }

    /// Determine the action to take based on the current TCP state and the
    /// incoming packet.
    pub fn action_for_tcp_packet(&self, header: &TcpHeader) -> TcpAction {
        if header.is_rst() {
            // no matter what state the connection is in, a reset closes it
            return TcpAction::Close;
        }
        match self.state {
            TcpState::SynSent => {
                if !header.is_syn() || !header.is_ack() {
                    return TcpAction::Reset;
                }
                TcpAction::ConnectAck
            }
            TcpState::SynReceived => {
                if !header.is_ack() {
                    return TcpAction::Reset;
                }
                let ack = u32::from_be(header.ack_number);
                if ack != self.last_sequence_sent + 1 {
                    return TcpAction::Reset;
                }
                TcpAction::Connect
            }

            TcpState::Established => {
                if header.is_fin() {
                    return TcpAction::FinAck;
                }
                if header.is_syn() {
                    return TcpAction::Reset;
                }
                TcpAction::Enqueue
            }

            TcpState::LastAck => TcpAction::Close,
        }
    }

    const MSS: usize = 1460;

    /// Complete any pending writes whose data has been fully acknowledged.
    fn process_ack(&mut self, ack_number: u32) {
        while let Some(front) = self.pending_writes.front() {
            // Check if the ACK covers this write's end sequence.
            // Use wrapping subtraction to handle sequence number wraparound.
            let acked = ack_number.wrapping_sub(front.end_sequence) < 0x80000000;
            if acked {
                let write = self.pending_writes.pop_front().unwrap();
                complete_op(write.callback, Ok(write.total_len));
            } else {
                break;
            }
        }
    }

    pub fn write(&mut self, data: &[u8], callback: AsyncCallback) -> Option<IoResult> {
        if !matches!(self.state, TcpState::Established) {
            return Some(Err(IoError::OperationFailed));
        }

        let mut offset = 0;
        while offset < data.len() {
            let end = (offset + Self::MSS).min(data.len());
            let chunk = &data[offset..end];
            let is_last = end == data.len();

            let flags = if is_last {
                TcpHeader::FLAG_ACK | TcpHeader::FLAG_PSH
            } else {
                TcpHeader::FLAG_ACK
            };

            let packet = TcpHeader::create_packet(
                self.local_address,
                self.local_port,
                self.remote_address,
                self.remote_port,
                self.last_sequence_sent,
                self.last_sequence_received,
                flags,
                chunk,
            );
            self.last_sequence_sent += chunk.len() as u32;
            net_respond(self.remote_address, packet);
            offset = end;
        }

        self.pending_writes.push_back(PendingWrite {
            end_sequence: self.last_sequence_sent,
            total_len: data.len() as u32,
            callback,
        });
        None
    }

    /// Send a FIN and complete any pending reads/writes with errors.
    pub fn close(&mut self) {
        // Complete pending reads with Ok(0) (EOF)
        while let Some(read) = self.pending_reads.pop_front() {
            complete_op(read.callback, Ok(0));
        }
        // Complete pending writes with error
        while let Some(write) = self.pending_writes.pop_front() {
            complete_op(write.callback, Err(IoError::OperationFailed));
        }

        if matches!(self.state, TcpState::Established) {
            let packet = TcpHeader::create_packet(
                self.local_address,
                self.local_port,
                self.remote_address,
                self.remote_port,
                self.last_sequence_sent,
                self.last_sequence_received,
                TcpHeader::FLAG_FIN | TcpHeader::FLAG_ACK,
                &[],
            );
            net_respond(self.remote_address, packet);
        }
    }

    pub fn local_port(&self) -> SocketPort {
        self.local_port
    }

    pub fn remote_address(&self) -> Ipv4Address {
        self.remote_address
    }

    pub fn remote_port(&self) -> SocketPort {
        self.remote_port
    }

    pub fn read(&mut self, buffer: &mut [u8], callback: AsyncCallback) -> Option<IoResult> {
        if !self.available_data.is_empty() {
            let copy_len = buffer.len().min(self.available_data.len());
            buffer[..copy_len].copy_from_slice(&self.available_data[..copy_len]);
            self.available_data.drain(..copy_len);
            return Some(Ok(copy_len as u32));
        }
        if matches!(self.state, TcpState::LastAck) {
            return Some(Ok(0));
        }
        let buffer_vaddr = VirtualAddress::new(buffer.as_ptr() as u32);
        let Some(buffer) = UserBuffer::capture(buffer_vaddr, buffer.len()) else {
            return Some(Err(IoError::InvalidArgument));
        };
        self.pending_reads.push_back(PendingRead { buffer, callback });
        None
    }

    /// Hand received bytes to the oldest waiting read, or keep them for the
    /// next one. Whatever does not fit in a waiting read's buffer is kept.
    fn deliver(&mut self, data: &[u8]) {
        let Some(read) = self.pending_reads.pop_front() else {
            self.available_data.extend_from_slice(data);
            return;
        };
        let delivered = read.buffer.write_at(0, data);
        self.available_data.extend_from_slice(&data[delivered..]);
        complete_op(read.callback, Ok(delivered as u32));
    }
}

#[cfg(test)]
mod tests {
    use super::TcpConnection;
    use crate::io::async_io::AsyncOpID;
    use crate::net::protocol::ipv4::Ipv4Address;
    use crate::net::socket::{port::SocketPort, SocketId};
    use crate::task::actions::memory::{map_memory, unmap_memory};
    use crate::task::id::TaskID;
    use crate::task::memory::MemoryBacking;

    fn connection() -> TcpConnection {
        TcpConnection::new(
            SocketId::new(1),
            SocketPort::new(4000),
            Ipv4Address([10, 0, 2, 2]),
            SocketPort::new(5000),
            true,
            None,
        )
    }

    /// Names no task, so completing a read only fills its buffer
    fn nobody() -> (TaskID, u32, AsyncOpID) {
        (TaskID::new(0xffff_0000), 0, AsyncOpID::new(0))
    }

    #[test_case]
    fn waiting_read_is_filled_across_pages() {
        let region = map_memory(None, 0x2000, MemoryBacking::FreeMemory).unwrap();
        let start = region + 0x1000 - 100;
        let read_buffer = unsafe { core::slice::from_raw_parts_mut(start.as_ptr_mut::<u8>(), 2000) };
        let segment: alloc::vec::Vec<u8> = (0..1400).map(|i| (i % 251) as u8).collect();

        let mut connection = connection();
        assert!(connection.read(read_buffer, nobody()).is_none());
        connection.deliver(&segment);

        let received = unsafe { core::slice::from_raw_parts(start.as_ptr::<u8>(), 1400) };
        assert_eq!(received, &segment[..]);
        assert!(connection.available_data.is_empty());
        unmap_memory(region, 0x2000).unwrap();
    }

    #[test_case]
    fn data_past_a_waiting_read_is_kept() {
        let mut read_buffer = [0u8; 50];
        let segment: alloc::vec::Vec<u8> = (0..80u8).collect();

        let mut connection = connection();
        assert!(connection.read(&mut read_buffer, nobody()).is_none());
        connection.deliver(&segment);

        assert_eq!(&read_buffer[..], &segment[..50]);
        assert_eq!(&connection.available_data[..], &segment[50..]);
    }
}
