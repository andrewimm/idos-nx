use alloc::rc::Rc;
use core::mem::ManuallyDrop;
use core::task::{RawWaker, RawWakerVTable, Waker};

/// Something a waker can point at. Wakers hold an `Rc` to it.
pub(crate) trait Wakeable: 'static {
    fn wake(this: &Rc<Self>);
}

pub(crate) fn waker_for<T: Wakeable>(target: Rc<T>) -> Waker {
    let raw = RawWaker::new(Rc::into_raw(target) as *const (), vtable::<T>());
    // Safety: the vtable functions uphold the RawWaker contract for a pointer
    // made by Rc::into_raw. The Rc is not atomic, which is sound only under
    // the crate-level rule that wakers stay within one IDOS task.
    unsafe { Waker::from_raw(raw) }
}

fn vtable<T: Wakeable>() -> &'static RawWakerVTable {
    &RawWakerVTable::new(
        clone_raw::<T>,
        wake_raw::<T>,
        wake_by_ref_raw::<T>,
        drop_raw::<T>,
    )
}

unsafe fn clone_raw<T: Wakeable>(ptr: *const ()) -> RawWaker {
    Rc::increment_strong_count(ptr as *const T);
    RawWaker::new(ptr, vtable::<T>())
}

unsafe fn wake_raw<T: Wakeable>(ptr: *const ()) {
    let target = Rc::from_raw(ptr as *const T);
    T::wake(&target);
}

unsafe fn wake_by_ref_raw<T: Wakeable>(ptr: *const ()) {
    let target = ManuallyDrop::new(Rc::from_raw(ptr as *const T));
    T::wake(&target);
}

unsafe fn drop_raw<T: Wakeable>(ptr: *const ()) {
    drop(Rc::from_raw(ptr as *const T));
}
