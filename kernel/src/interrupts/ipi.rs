use core::arch::global_asm;

use crate::task::scheduling::{get_cpu_scheduler, get_lapic};

use super::stack::StackFrame;

/// The BSP is connected to the PIT. When it receives a timer interrupt, it
/// sends a secondary IPI to all of the other processors in the system. This
/// allows them to respond to the timer the same way the BSP does.
///
/// This is a hand-written stub (rather than an `extern "x86-interrupt"` fn) so
/// it can save the interrupted context's data segments and load kernel
/// selectors before running any Rust. An AP can receive this IPI while running
/// ring 3 code that left DS/ES null/invalid, which would otherwise #GP on real
/// hardware the moment the handler dereferences a kernel pointer.
///
/// ...we might need to do this for all exceptions eventually
global_asm!(
    r#"
.global pit_cascade

pit_cascade:
    push eax
    push ecx
    push edx
    push ebx
    push ebp
    push esi
    push edi

    # Capture the StackFrame base before saving the segment registers below (the
    # size of `push ds`/`push es` is unreliable on i386/QEMU). Above the 7 GPRs
    # at ebx sits the CPU's StackFrame (no error/IRQ word for this vector).
    mov ebx, esp

    # Save through a GPR as 32-bit dwords — `push ds`/`pop ds` move an unreliable
    # number of bytes on i386/QEMU and desync the stack.
    mov eax, ds
    push eax
    mov eax, es
    push eax
    mov eax, 0x10
    mov ds, eax
    mov es, eax

    lea eax, [ebx + 7*4]        # arg1: &StackFrame
    push eax
    call _pit_cascade_inner
    add esp, 4

    pop eax
    mov es, eax
    pop eax
    mov ds, eax
    pop edi
    pop esi
    pop ebp
    pop ebx
    pop edx
    pop ecx
    pop eax

    iretd
"#
);

#[no_mangle]
pub extern "C" fn _pit_cascade_inner(stack_frame: &StackFrame) {
    let scheduler = get_cpu_scheduler();
    let is_user = stack_frame.cs & 3 != 0 || stack_frame.eflags & 0x20000 != 0;
    scheduler.record_tick(is_user);
    scheduler.tick();
    get_lapic().eoi();
}
