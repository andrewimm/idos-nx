use core::sync::atomic::AtomicU32;

use self::protocol::ResourceId;

pub mod commands;
pub mod protocol;

static NEXT_RESOURCE_ID: AtomicU32 = AtomicU32::new(1);

pub fn get_next_resource_id() -> ResourceId {
    let next = NEXT_RESOURCE_ID.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    ResourceId(next)
}
