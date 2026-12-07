use super::*;
use crate::cpu::protected_mode::SegmentDescriptor;
use crate::cpu::{CpuStepResult, SegmentState};
use crate::registers::SegmentReg;

// Intel 80286/80287 PRM (1987), PDF p. 257 (printed B-49): same-level
// frames, CS RPL, and clearing TF/NT while only interrupt gates clear IF.
const RETURN_IP: u16 = 0x4567;
const HANDLER_IP: u16 = 0x3456;
const HANDLER_ADDRESS: usize = 0x13456;
const STACK_BASE: usize = 0x20000;

fn setup(gate_access: u8, code_access: u8, flags: u16, sp: u16, limit: u16) -> (Cpu, Vec<u8>) {
    let (mut cpu, mut memory) = fixture(VECTOR, gate_access);
    memory.resize(0x30000, 0xCC);
    set_handler_code(&mut memory, code_access, HANDLER_IP, 0xFFFF);
    [cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.bp, cpu.si, cpu.di] =
        [0xA55A, 0x1234, 0x5678, 0x9ABC, 0xDEF0, 0x2468, 0x1357];
    cpu.cs = SegmentState::from_descriptor(
        0x0033,
        SegmentDescriptor {
            base: 0x4000,
            limit: 0xFFFF,
            access: 0xFB,
        },
    );
    cpu.ss = SegmentState::from_descriptor(
        0x0023,
        SegmentDescriptor {
            base: STACK_BASE as u32,
            limit,
            access: 0xF3,
        },
    );
    for (reg, selector, base) in [
        (SegmentReg::Ds, 0x002B, 0x6000),
        (SegmentReg::Es, 0x003B, 0x8000),
    ] {
        cpu.set_segment_state(
            reg,
            SegmentState::from_descriptor(
                selector,
                SegmentDescriptor {
                    base,
                    limit: 0xFFFF,
                    access: 0xF3,
                },
            ),
        );
    }
    cpu.flags = flags;
    cpu.sp = sp;
    cpu.halted = true;
    // The return CS descriptor already has its accessed bit set.
    memory[0x2030..0x2038].copy_from_slice(&[0xFF, 0xFF, 0, 0x40, 0, 0xFB, 0, 0]);
    let [low, high] = limit.to_le_bytes();
    memory[0x2020..0x2028].copy_from_slice(&[low, high, 0, 0, 2, 0xF3, 0, 0]);
    memory[HANDLER_ADDRESS] = 0x90; // NOP verifies the installed CS base.
    (cpu, memory)
}

fn expected_frame(return_ip: u16, flags: u16, error_code: Option<u16>) -> Vec<u8> {
    let mut frame = Vec::new();
    if let Some(code) = error_code {
        frame.extend_from_slice(&code.to_le_bytes());
    }
    frame.extend_from_slice(&return_ip.to_le_bytes());
    frame.extend_from_slice(&0x0033u16.to_le_bytes());
    frame.extend_from_slice(&flags.to_le_bytes());
    frame
}

fn check_entry(
    gate_access: u8,
    code_access: u8,
    error_code: Option<u16>,
    flags: u16,
    expected_flags: u16,
    stack: (u16, u16, u16), // Initial SP, expected frame SP, inclusive limit.
) -> (Cpu, Vec<u8>, CpuSnapshot) {
    let (sp, frame_sp, limit) = stack;
    let (mut cpu, mut memory) = setup(gate_access, code_access, flags, sp, limit);
    let before = CpuSnapshot::new(&cpu);
    let mut expected_cpu = before;
    expected_cpu.general[4] = frame_sp;
    expected_cpu.segments[0] = (0x001B, Some((0x10000, 0xFFFF, code_access)));
    expected_cpu.ip = HANDLER_IP;
    expected_cpu.flags = expected_flags;
    expected_cpu.halted = false;
    let mut expected_memory = memory.clone();
    let frame = expected_frame(RETURN_IP, flags, error_code);
    let address = STACK_BASE + usize::from(frame_sp);
    expected_memory[address..address + frame.len()].copy_from_slice(&frame);
    expected_memory[0x201D] |= 1; // Destination code descriptor's accessed bit.

    cpu.enter_protected_mode_interrupt(
        &mut memory,
        VECTOR,
        RETURN_IP,
        error_code.is_none(),
        error_code,
    )
    .expect("same-CPL interrupt entry must complete without a host panic");
    let mut actual_cpu = CpuSnapshot::new(&cpu);
    // Existing code does not depend on the cached A bit. Check its architectural
    // effect in descriptor memory, independently of cache bookkeeping.
    actual_cpu.segments[0].1.as_mut().unwrap().2 &= !1;
    expected_cpu.segments[0].1.as_mut().unwrap().2 &= !1;
    assert_eq!(actual_cpu, expected_cpu);
    assert_eq!(
        memory, expected_memory,
        "only the frame and code accessed bit may change"
    );
    (cpu, memory, before)
}

#[test]
fn same_level_entry_installs_the_complete_frame_state_and_gate_specific_flags() {
    // Cover each gate kind, code kind, error-word form and flag transition
    // without repeating their full Cartesian product.
    for (gate_access, code_access, error_code, frame_sp, flags, expected_flags) in [
        (0xE6, 0xFA, None, 0x00FA, 0x7FD7, 0x3CD7),
        (0xE7, 0x9E, Some(0), 0x00F8, 0x7FD7, 0x3ED7),
        (0xE6, 0x9E, Some(0xABCD), 0x00F8, 0x7DD7, 0x3CD7),
        (0xE7, 0xFA, None, 0x00FA, 0x7DD7, 0x3CD7),
        (0xE6, 0xFA, Some(0), 0x00F8, 0x3ED7, 0x3CD7),
        (0xE7, 0x9E, Some(0xABCD), 0x00F8, 0x3ED7, 0x3ED7),
    ] {
        let (mut cpu, mut memory, _) = check_entry(
            gate_access,
            code_access,
            error_code,
            flags,
            expected_flags,
            (0x0100, frame_sp, 0xFFFF),
        );
        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!(
            cpu.ip, 0x3457,
            "fetch the NOP through the installed CS cache"
        );
    }
}

#[test]
fn same_level_entry_accepts_exact_fit_and_wrapped_stack_pointers() {
    for (error_code, sp, frame_sp, limit) in [
        (None, 0, 0xFFFA, 0xFFFF),
        (Some(0), 0, 0xFFF8, 0xFFFF),
        (None, 6, 0, 5),
        (Some(0), 8, 0, 7),
        (None, 9, 3, 0xFFFF),
        (Some(0), 9, 1, 0xFFFF),
    ] {
        check_entry(
            0xE6,
            0xFA,
            error_code,
            0x7FD7,
            0x3CD7,
            (sp, frame_sp, limit),
        );
    }
}

#[test]
fn same_level_interrupt_frames_allow_iret_after_discarding_any_error_word() {
    for (gate_access, code_access, error_code, frame_sp, expected_flags) in [
        (0xE6, 0xFA, None, 0x00FA, 0x3CD7),
        (0xE7, 0x9E, Some(0), 0x00F8, 0x3ED7),
        (0xE6, 0xFA, Some(0xABCD), 0x00F8, 0x3CD7),
    ] {
        let (mut cpu, mut memory, mut caller) = check_entry(
            gate_access,
            code_access,
            error_code,
            0x7FD7,
            expected_flags,
            (0x0100, frame_sp, 0xFFFF),
        );
        let steps = if error_code.is_some() {
            // The guest handler removes the error word, then executes IRET.
            memory[HANDLER_ADDRESS..HANDLER_ADDRESS + 4].copy_from_slice(&[0x83, 0xC4, 2, 0xCF]);
            2
        } else {
            memory[HANDLER_ADDRESS] = 0xCF;
            1
        };
        let original_memory = memory.clone();
        for _ in 0..steps {
            assert!(matches!(
                cpu.step(&mut memory).unwrap(),
                CpuStepResult::Continue
            ));
        }
        caller.ip = RETURN_IP;
        caller.halted = false;
        assert_eq!(CpuSnapshot::new(&cpu), caller);
        assert_eq!(
            memory, original_memory,
            "the handler must leave the frame intact"
        );
    }
}

fn assert_routed_frame(cpu: &Cpu, memory: &[u8], return_ip: u16, error_code: Option<u16>) {
    let frame_sp = if error_code.is_some() { 0x00F8 } else { 0x00FA };
    assert_eq!(cpu.sp, frame_sp);
    assert_eq!(cpu.ip, HANDLER_IP);
    assert_eq!(cpu.cs.value, 0x001B);
    assert_eq!(cpu.cpl, 3);
    assert_eq!(cpu.flags, 0x3CD7);
    assert!(!cpu.halted);
    let frame = expected_frame(return_ip, 0x7FD7, error_code);
    let address = STACK_BASE + usize::from(frame_sp);
    assert_eq!(&memory[address..address + frame.len()], frame.as_slice());
}

#[test]
fn interrupt_delivery_faults_enter_exception_handlers_with_the_correct_restart_ip_and_ext() {
    // CPL 3, DPL 0, P=0: software INT fails DPL with #GP and EXT=0;
    // an external IRQ bypasses DPL, then fails presence with #NP and EXT=1.
    for (software, fault_vector, error_code) in [(true, 13u8, 0x011A), (false, 11, 0x011B)] {
        let (mut cpu, mut memory) = setup(0x06, 0xFA, 0x7FD7, 0x0100, 0xFFFF);
        let address = IDT_BASE + usize::from(fault_vector) * 8;
        // The exception handler's own DPL-0 gate must be accessible to faults.
        memory[address..address + 8].copy_from_slice(&[0x56, 0x34, 0x18, 0, 0, 0x86, 0, 0]);
        let restart_ip = if software { RETURN_IP } else { cpu.ip };
        let mut expected_memory = memory.clone();
        let frame = expected_frame(restart_ip, 0x7FD7, Some(error_code));
        expected_memory[STACK_BASE + 0x00F8..STACK_BASE + 0x0100].copy_from_slice(&frame);
        expected_memory[0x201D] |= 1;
        cpu.enter_interrupt(&mut memory, VECTOR, restart_ip, software)
            .expect("the delivery fault must enter its guest exception handler");
        assert_routed_frame(&cpu, &memory, restart_ip, Some(error_code));
        assert_eq!(
            memory, expected_memory,
            "only the exception frame and code accessed bit may change"
        );
    }
}

#[test]
fn interrupt_delivery_host_errors_propagate_without_entering_an_exception_handler() {
    for software in [true, false] {
        let (mut cpu, mut memory) = setup(0xE6, 0xFA, 0x7FD7, 0x0100, 0xFFFF);
        memory.truncate(IDT_BASE + 0x011F); // The requested gate's last byte is unbacked.
        let before = CpuSnapshot::new(&cpu);
        let original_memory = memory.clone();
        let result = cpu.enter_interrupt(&mut memory, VECTOR, RETURN_IP, software);
        assert!(
            matches!(&result, Err(CpuError::MemoryError(_))),
            "expected the original host memory error, got {result:?}"
        );
        assert_eq!(CpuSnapshot::new(&cpu), before);
        assert_eq!(memory, original_memory);
    }
}

#[test]
fn interrupt_callers_save_current_ip_without_an_error_word_for_software_and_hardware() {
    for software in [true, false] {
        let (mut cpu, mut memory) = setup(0xE6, 0xFA, 0x7FD7, 0x0100, 0xFFFF);
        // Current IP differs from the restart argument, which normal INT/IRQ
        // delivery must not save. Even vector 13 must not invent an error word.
        memory.copy_within(IDT_BASE + 0x0118..IDT_BASE + 0x0120, IDT_BASE + 0x0068);
        cpu.enter_interrupt(&mut memory, 13, RETURN_IP, software)
            .unwrap();
        assert_routed_frame(&cpu, &memory, 0x1234, None);
    }
}

#[test]
fn fault_callers_save_restart_ip_and_each_faults_actual_error_word() {
    // Independent expected vectors and frame words; do not use the production
    // error_code() accessor to construct expected results.
    for (fault, vector, error_code) in [
        (CpuFault::DivideError, 0u8, None),
        (CpuFault::BoundRangeExceeded, 5, None),
        (CpuFault::UndefinedOpcode, 6, None),
        (CpuFault::InvalidTSS(0), 10, Some(0)),
        (CpuFault::SegmentNotPresent(0), 11, Some(0)),
        (CpuFault::StackSegment(0), 12, Some(0)),
        (CpuFault::GeneralProtection(0), 13, Some(0)),
        (CpuFault::InvalidTSS(0xFFFF), 10, Some(0xFFFF)),
        (CpuFault::SegmentNotPresent(0xFFFF), 11, Some(0xFFFF)),
        (CpuFault::StackSegment(0xFFFF), 12, Some(0xFFFF)),
        (CpuFault::GeneralProtection(0xFFFF), 13, Some(0xFFFF)),
    ] {
        // DPL 0 gate at CPL 3 also verifies successful fault entry bypasses DPL.
        let (mut cpu, mut memory) = setup(0x86, 0xFA, 0x7FD7, 0x0100, 0xFFFF);
        memory.copy_within(
            IDT_BASE + 0x0118..IDT_BASE + 0x0120,
            IDT_BASE + usize::from(vector) * 8,
        );
        cpu.enter_fault(&mut memory, fault, RETURN_IP).unwrap();
        assert_routed_frame(&cpu, &memory, RETURN_IP, error_code);
    }
}
