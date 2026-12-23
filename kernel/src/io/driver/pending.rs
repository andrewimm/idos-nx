use core::sync::atomic::{AtomicU32, Ordering};

use alloc::collections::BTreeMap;
use spin::Mutex;

use crate::{
    io::{
        async_io::{AsyncOpID, ASYNC_OP_CLOSE, ASYNC_OP_SHARE},
        filesystem::driver::AsyncIOCallback,
        handle::Handle,
    },
    task::{
        actions::memory::{finish_file_mapping, PendingMapping},
        actions::send_message,
        id::TaskID,
        map::get_task,
        paging::{finish_page_in, PendingPageIn},
        switching::get_current_id,
    },
};

use super::comms::DriverIoAction;

use idos_api::io::error::{IoError, IoResult};

struct IncomingRequest {
    // information on the handle/op performing the async action:
    /// The ID of the driver task
    pub driver_id: TaskID,
    /// The ID of the originating task
    pub source_task: TaskID,
    /// The index of the async io handle pointing to this file
    pub source_io: u32,
    /// The individual async op
    pub source_op: AsyncOpID,

    // the actual action data:
    /// The action to encode and send to the driver
    pub action: DriverIoAction,
    pub settle: Settle,
}

/// Where the driver's answer to a request goes
enum Settle {
    /// To the op on the IO handle named by the request
    IoOp,
    Mapping(PendingMapping),
    PageIn(PendingPageIn),
}

static PENDING_REQUESTS: Mutex<BTreeMap<u32, IncomingRequest>> = Mutex::new(BTreeMap::new());
static NEXT_REQUEST: AtomicU32 = AtomicU32::new(0);

pub fn send_async_request(driver_id: TaskID, io_callback: AsyncIOCallback, action: DriverIoAction) {
    send_request(IncomingRequest {
        driver_id,
        source_task: io_callback.0,
        source_io: io_callback.1,
        source_op: io_callback.2,
        action,
        settle: Settle::IoOp,
    });
}

pub fn send_mapping_request(driver_id: TaskID, action: DriverIoAction, pending: PendingMapping) {
    send_settled_request(driver_id, action, Settle::Mapping(pending));
}

pub fn send_page_in_request(driver_id: TaskID, action: DriverIoAction, pending: PendingPageIn) {
    send_settled_request(driver_id, action, Settle::PageIn(pending));
}

fn send_settled_request(driver_id: TaskID, action: DriverIoAction, settle: Settle) {
    send_request(IncomingRequest {
        driver_id,
        source_task: get_current_id(),
        source_io: 0,
        source_op: AsyncOpID::new(0),
        action,
        settle,
    });
}

fn send_request(request: IncomingRequest) {
    let driver_id = request.driver_id;
    let request_id = NEXT_REQUEST.fetch_add(1, Ordering::SeqCst);
    let message = request.action.encode_to_message(request_id);
    PENDING_REQUESTS.lock().insert(request_id, request);
    send_message(driver_id, message, 0xffffffff);
}

pub fn request_complete(request_id: u32, return_value: IoResult) {
    let current_id = get_current_id();
    let pending_request = PENDING_REQUESTS.lock().remove(&request_id);
    let Some(request) = pending_request else {
        return;
    };
    if request.driver_id != current_id {
        // TODO: shouldn't be a panic, should be an error
        panic!("Can't respond to a request for a different driver");
    }
    match request.settle {
        Settle::Mapping(pending) => return finish_file_mapping(pending, return_value),
        Settle::PageIn(pending) => return finish_page_in(pending, return_value),
        Settle::IoOp => (),
    }
    // Nothing waits on the answer to removing a mapping
    if let DriverIoAction::RemoveFileMapping { .. } = request.action {
        return;
    }
    let Some(task_lock) = get_task(request.source_task) else {
        return;
    };

    let io_entry = task_lock.read().async_io_complete(request.source_io);
    let Some(entry) = io_entry else {
        return;
    };
    let Some(op) = entry
        .inner()
        .async_complete(request.source_op, return_value.clone())
    else {
        return;
    };
    // If the operation was successful, and it was a close or share,
    // we need to remove the original handle. It would be incorrect
    // to prematurely remove it before the result is known.
    if let Ok(_) = return_value {
        op.maybe_close_handle(task_lock, request.source_io);
    }
}
