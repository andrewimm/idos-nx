use core::sync::atomic::{self, AtomicU32, Ordering};

#[derive(Copy, Clone)]
#[repr(transparent)]
pub struct TaskID(u32);

impl TaskID {
    pub const fn new(id: u32) -> Self {
        Self(id)
    }
}

impl core::cmp::Ord for TaskID {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for TaskID {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for TaskID {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for TaskID {}

impl Into<u32> for TaskID {
    fn into(self) -> u32 {
        self.0
    }
}

impl core::fmt::Debug for TaskID {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Task({})", self.0)
    }
}

impl core::fmt::Display for TaskID {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0)
    }
}

pub struct IdGenerator(AtomicU32);

impl IdGenerator {
    pub const fn new() -> Self {
        Self(AtomicU32::new(1))
    }

    pub fn next(&self) -> TaskID {
        let id = self.0.fetch_add(1, atomic::Ordering::SeqCst);
        TaskID::new(id)
    }
}

pub struct AtomicTaskID(AtomicU32);

impl AtomicTaskID {
    pub const fn new(id: u32) -> Self {
        Self(AtomicU32::new(id))
    }

    pub fn swap(&self, id: TaskID, order: Ordering) -> TaskID {
        TaskID::new(self.0.swap(id.into(), order))
    }

    pub fn load(&self, order: Ordering) -> TaskID {
        TaskID::new(self.0.load(order))
    }

    pub fn compare_exchange(
        &self,
        current: TaskID,
        new: TaskID,
        success: Ordering,
        failure: Ordering,
    ) -> Result<TaskID, TaskID> {
        self.0
            .compare_exchange(current.into(), new.into(), success, failure)
            .map(TaskID::new)
            .map_err(TaskID::new)
    }
}

impl Clone for AtomicTaskID {
    fn clone(&self) -> Self {
        Self(AtomicU32::new(self.0.load(Ordering::SeqCst)))
    }
}
