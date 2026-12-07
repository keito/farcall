use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{Cpu, CpuError, CpuFault, CpuModel};

mod entry;

// Intel 80286/80287 PRM (1987), PDF pp. 163-164, 168 (printed 9-1,
// 9-2, 9-6), especially Table 9-1. EXT=0 except for explicit hardware-IRQ tests.
const IDT_BASE: usize = 0x12003;
const VECTOR: u8 = 0x23;
const ERROR_CODE: u16 = 0x011A;
type GateFields = (u16, u16, u8);

fn fixture(vector: u8, access: u8) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.msw |= 1;
    cpu.cpl = 3;
    cpu.flags = 0x42D7;
    cpu.ip = 0x1234;
    cpu.sp = 0x7FFE;
    cpu.idtr.base = IDT_BASE as u32;
    cpu.idtr.limit = 0x07FF;
    cpu.gdtr.base = 0x2000;
    cpu.gdtr.limit = 0x07FF;
    let mut memory = vec![0xCC; 0x13000];
    let bytes = [0x56, 0x34, 0x18, 0, 0, access, 0, 0];
    let offset = usize::from(vector) * 8;
    memory[IDT_BASE + offset..IDT_BASE + offset + 8].copy_from_slice(&bytes);
    (cpu, memory)
}

fn validate(cpu: &Cpu, memory: &[u8], vector: u8, software: bool) -> Result<GateFields, CpuError> {
    let before = CpuSnapshot::new(cpu);
    let result = cpu.validate_interrupt_gate(memory, vector, software);
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "validation preserves CPU state"
    );
    result.map(|gate| {
        (
            gate.destination_offset,
            gate.destination_selector,
            gate.access,
        )
    })
}

fn enter_interrupt(cpu: &mut Cpu, memory: &mut [u8], software: bool) -> Result<(), CpuError> {
    let before = CpuSnapshot::new(cpu);
    let original_memory = memory.to_vec();
    let error_code = if software { None } else { Some(0) };
    let result = cpu.enter_protected_mode_interrupt(memory, VECTOR, 0x1234, software, error_code);
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "rejected interrupt must preserve CPU state"
    );
    assert_eq!(
        memory, original_memory,
        "rejected interrupt must preserve memory"
    );
    result
}

#[test]
fn gate_code_segment_validation_accepts_conforming_code_and_ignores_selector_rpl() {
    // Both nonconforming DPL-3 and conforming DPL-0 code are accessible
    // at CPL 3. RPL in the gate's destination selector is ignored.
    for code_access in [0xFA, 0x9E] {
        let (cpu, mut memory) = fixture(VECTOR, 0xE6);
        memory[0x2018..0x2020].copy_from_slice(&[0xAB, 0x89, 0x56, 0x34, 2, code_access, 0, 0]);
        let before = CpuSnapshot::new(&cpu);
        let descriptor = cpu.validate_gate_code_segment(&memory, 0x001B).unwrap();
        assert_eq!(
            (descriptor.base, descriptor.limit, descriptor.access),
            (0x23456, 0x89AB, code_access)
        );
        assert_eq!(CpuSnapshot::new(&cpu), before);
    }
}

#[test]
fn protected_interrupt_entry_reports_gate_faults_before_reading_the_code_descriptor() {
    for (gate_access, software, not_present) in [
        (0x02, false, false), // Invalid gate type.
        (0x86, true, false),  // Gate DPL rejects the software INT.
        (0x66, false, true),  // Valid gate type, but not present.
    ] {
        let (mut cpu, mut memory) = fixture(VECTOR, gate_access);
        // Reading the destination descriptor would reach unsupported physical
        // addressing. The gate fault must be returned before any such lookup.
        cpu.gdtr.base = 0xFFFFFF;
        cpu.gdtr.limit = 0xFFFF;
        check_fault(
            enter_interrupt(&mut cpu, &mut memory, software),
            not_present,
        );
    }
}

#[test]
fn protected_interrupt_routing_distinguishes_software_int_from_external_irq() {
    // Intel 80286/80287 PRM (1987), PDF pp. 167-168 (printed 9-5/9-6).
    // CPL 3, DPL 0, P=0: software INT fails the DPL check with EXT=0;
    // a hardware IRQ bypasses DPL, then fails presence with EXT=1.
    for (software, expected_vector, expected_code) in [(true, 13, 0x011A), (false, 11, 0x011B)] {
        let (mut cpu, mut memory) = fixture(VECTOR, 0x06);
        let before = CpuSnapshot::new(&cpu);
        let original_memory = memory.clone();
        let result = cpu.enter_interrupt(&mut memory, VECTOR, 0x4567, software);
        let fault = match result {
            Err(CpuError::Fault(fault)) => fault,
            other => panic!("expected interrupt gate validation fault, got {other:?}"),
        };
        assert_eq!(fault.vector(), expected_vector, "software={software}");
        assert_eq!(
            fault.error_code(),
            Some(expected_code),
            "software={software}"
        );
        assert_eq!(CpuSnapshot::new(&cpu), before);
        assert_eq!(memory, original_memory);
    }
}

#[test]
fn protected_interrupt_entry_reports_destination_faults_with_the_code_selector() {
    for (cpl, code_access, expected_vector) in [
        (3, 0x92, 13), // Data segment.
        (3, 0x12, 13), // Data segment rejected before its presence bit.
        (3, 0x1A, 11), // Code segment not present.
        (0, 0xFA, 13), // Destination DPL exceeds CPL.
        (0, 0x7A, 13), // DPL failure wins over presence failure.
    ] {
        let (mut cpu, mut memory) = fixture(VECTOR, 0xE7);
        cpu.cpl = cpl;
        memory[IDT_BASE + 0x011A..IDT_BASE + 0x011C].copy_from_slice(&[0x1B, 0]);
        memory[0x2018..0x2020].copy_from_slice(&[0xAB, 0x89, 0x56, 0x34, 2, code_access, 0, 0]);
        let fault = match enter_interrupt(&mut cpu, &mut memory, false) {
            Err(CpuError::Fault(fault)) => fault,
            other => panic!("expected a destination code-segment fault, got {other:?}"),
        };
        assert_eq!(fault.vector(), expected_vector);
        match fault {
            CpuFault::GeneralProtection(code) | CpuFault::SegmentNotPresent(code) => {
                assert_eq!(code, 0x0018, "identify the code selector with RPL cleared");
            }
            other => panic!("unexpected fault: {other}"),
        }
    }
}

fn check_fault<T: std::fmt::Debug>(result: Result<T, CpuError>, not_present: bool) {
    match result {
        Err(CpuError::Fault(CpuFault::SegmentNotPresent(code))) if not_present => {
            assert_eq!(code, ERROR_CODE);
        }
        Err(CpuError::Fault(CpuFault::GeneralProtection(code))) if !not_present => {
            assert_eq!(code, ERROR_CODE);
        }
        other => panic!(
            "expected {}({ERROR_CODE:04X}), got {other:?}",
            if not_present { "#NP" } else { "#GP" }
        ),
    }
}

fn set_handler_code(memory: &mut [u8], code_access: u8, offset: u16, limit: u16) {
    memory[IDT_BASE + 0x0118..IDT_BASE + 0x011A].copy_from_slice(&offset.to_le_bytes());
    let [low, high] = limit.to_le_bytes();
    memory[0x2018..0x2020].copy_from_slice(&[low, high, 0, 0, 1, code_access, 0, 0]);
}

fn assert_rejected_entry(
    cpu: &mut Cpu,
    memory: &mut [u8],
    error_code: Option<u16>,
    expected: CpuFault,
) {
    let before = CpuSnapshot::new(cpu);
    let original_memory = memory.to_vec();
    let result = cpu.enter_protected_mode_interrupt(memory, VECTOR, 0x4567, false, error_code);
    match result {
        Err(CpuError::Fault(actual)) => {
            assert_eq!(
                (actual.vector(), actual.error_code()),
                (expected.vector(), expected.error_code()),
                "expected {expected}, got {actual}"
            );
        }
        other => panic!("expected {expected}, got {other:?}"),
    }
    assert_eq!(CpuSnapshot::new(cpu), before);
    assert_eq!(memory, original_memory);
}

#[test]
fn same_level_interrupt_validates_all_frame_backing_memory_before_writing() {
    for gate_access in [0xE6, 0xE7] {
        for code_access in [0xFA, 0x9E] {
            for (error_code, frame_size) in [(None, 6u16), (Some(0), 8), (Some(0xABCD), 8)] {
                for available in 0..usize::from(frame_size) {
                    let (mut cpu, mut memory) = fixture(VECTOR, gate_access);
                    set_handler_code(&mut memory, code_access, 0x3456, 0xFFFF);
                    cpu.sp = frame_size; // Candidate SP is zero.
                    cpu.ss.value = 0x0023;
                    let stack = cpu.ss.cache.as_mut().unwrap();
                    stack.base = 0x18000; // Beyond the IDT, GDT and original memory.
                    stack.limit = 0xFFFF;
                    stack.access = 0xF3;
                    memory.resize(0x18000 + available, 0xCC);
                    let before = CpuSnapshot::new(&cpu);
                    let original_memory = memory.clone();
                    let result = cpu.enter_protected_mode_interrupt(
                        &mut memory,
                        VECTOR,
                        0x4567,
                        false,
                        error_code,
                    );
                    assert!(
                        matches!(result, Err(CpuError::MemoryError(_))),
                        "available={available}, frame_size={frame_size}: expected a host memory error, got {result:?}"
                    );
                    assert_eq!(CpuSnapshot::new(&cpu), before);
                    assert_eq!(memory, original_memory, "no partial frame writes");
                }
            }
        }
    }
}

#[test]
fn same_level_interrupt_rejects_handler_offsets_beyond_the_limit_without_changes() {
    // Intel 80286/80287 PRM (1987), PDF p. 257 (printed B-49).
    for gate_access in [0xE6, 0xE7] {
        for code_access in [0xFA, 0x9E] {
            for error_code in [None, Some(0), Some(0xABCD)] {
                for (offset, limit) in [(1, 0), (0x3456, 0x3455), (0xFFFF, 0xFFFE)] {
                    let (mut cpu, mut memory) = fixture(VECTOR, gate_access);
                    set_handler_code(&mut memory, code_access, offset, limit);
                    assert_rejected_entry(
                        &mut cpu,
                        &mut memory,
                        error_code,
                        CpuFault::GeneralProtection(0),
                    );
                }
            }
        }
    }
}

#[test]
fn same_level_interrupt_checks_stack_space_before_handler_offset() {
    for code_access in [0xFA, 0x9E] {
        for error_code in [None, Some(0)] {
            let (mut cpu, mut memory) = fixture(VECTOR, 0xE6);
            set_handler_code(&mut memory, code_access, 1, 0);
            cpu.sp = 6;
            cpu.ss.cache.as_mut().unwrap().limit = 4;
            assert_rejected_entry(&mut cpu, &mut memory, error_code, CpuFault::StackSegment(0));
        }
    }
}

fn check_same_level_stack_fault(
    code_access: u8,
    error_code: Option<u16>,
    sp: u16,
    limit: u16,
    down: bool,
) {
    let (mut cpu, mut memory) = fixture(VECTOR, 0xE6);
    // Nonconforming DPL-3 and conforming DPL-0 targets both retain CPL 3.
    set_handler_code(&mut memory, code_access, 0x3456, 0xFFFF);
    cpu.sp = sp;
    cpu.ss.value = 0x0023;
    let stack = cpu.ss.cache.as_mut().unwrap();
    stack.base = 0x3000;
    stack.limit = limit;
    stack.access = if down { 0xF7 } else { 0xF3 };
    assert_rejected_entry(&mut cpu, &mut memory, error_code, CpuFault::StackSegment(0));
}

#[test]
fn same_level_interrupt_stack_limit_faults_preserve_state_for_six_and_eight_byte_frames() {
    for code_access in [0xFA, 0x9E] {
        for (error_code, sp, limit) in [
            (None, 6, 4),    // Frame needs bytes 0 through 5.
            (Some(0), 8, 6), // Zero still needs an error-code word.
            (Some(0xABCD), 8, 6),
            (Some(0), 6, 0xFFFF), // Six bytes would fit, eight cross FFFFh.
            (None, 0, 0xFFFE),    // Wrapped candidate SP: final frame byte is FFFFh.
            (Some(0), 0, 0xFFFE),
        ] {
            check_same_level_stack_fault(code_access, error_code, sp, limit, false);
        }
    }
}

#[test]
fn same_level_interrupt_frames_cannot_wrap_within_the_frame() {
    for code_access in [0xFA, 0x9E] {
        for sp in 1..=5 {
            check_same_level_stack_fault(code_access, None, sp, 0xFFFF, false);
        }
        for sp in 1..=7 {
            check_same_level_stack_fault(code_access, Some(0), sp, 0xFFFF, false);
        }
    }
}

#[test]
fn same_level_interrupt_expand_down_stacks_reject_a_frame_starting_at_the_limit() {
    for code_access in [0xFA, 0x9E] {
        check_same_level_stack_fault(code_access, None, 0x0100, 0x00FA, true);
        check_same_level_stack_fault(code_access, Some(0), 0x0100, 0x00F8, true);
    }
}

fn fault_cases() -> [(CpuFault, Option<u16>); 11] {
    [
        (CpuFault::DivideError, None),
        (CpuFault::BoundRangeExceeded, None),
        (CpuFault::UndefinedOpcode, None),
        (CpuFault::InvalidTSS(0), Some(0)),
        (CpuFault::SegmentNotPresent(0), Some(0)),
        (CpuFault::StackSegment(0), Some(0)),
        (CpuFault::GeneralProtection(0), Some(0)),
        (CpuFault::InvalidTSS(0xFFFF), Some(0xFFFF)),
        (CpuFault::SegmentNotPresent(0xFFFF), Some(0xFFFF)),
        (CpuFault::StackSegment(0xFFFF), Some(0xFFFF)),
        (CpuFault::GeneralProtection(0xFFFF), Some(0xFFFF)),
    ]
}

#[test]
fn fault_error_codes_distinguish_zero_words_from_no_error_word() {
    for (fault, expected) in fault_cases() {
        assert_eq!(fault.error_code(), expected, "fault={fault}");
    }
}

#[test]
fn protected_fault_entry_bypasses_gate_dpl_and_preserves_state_on_validation_failure() {
    for (fault, _) in fault_cases() {
        let vector = fault.vector();
        // CPL 3, DPL 0, interrupt gate, P=0: fault entry must ignore DPL
        // and report #NP, rather than software INT's #GP or a host panic.
        let (mut cpu, mut memory) = fixture(vector, 0x06);
        cpu.gdtr.base = 0xFFFFFF;
        cpu.gdtr.limit = 0xFFFF;
        let before = CpuSnapshot::new(&cpu);
        let original_memory = memory.clone();
        let result = cpu.enter_fault(&mut memory, fault, 0x4567);
        let expected_code = u16::from(vector) * 8 + 2;
        assert!(
            matches!(result, Err(CpuError::Fault(CpuFault::SegmentNotPresent(code))) if code == expected_code),
            "vector={vector:02X}: expected #NP({expected_code:04X})"
        );
        assert_eq!(CpuSnapshot::new(&cpu), before);
        assert_eq!(memory, original_memory);
    }
}

#[test]
fn interrupt_gate_validation_reads_the_idt_including_vector_zero_without_using_the_gdt() {
    for vector in [0, 13, VECTOR, 255] {
        let (mut cpu, memory) = fixture(vector, 0xE6);
        cpu.gdtr.base = 0xFFFFFF;
        cpu.gdtr.limit = 0;
        assert_eq!(
            validate(&cpu, &memory, vector, false).unwrap(),
            (0x3456, 0x0018, 0xE6)
        );
    }
}

#[test]
fn interrupt_gate_validation_enforces_the_complete_idt_entry_limit() {
    let (mut cpu, memory) = fixture(VECTOR, 0xE6);
    // Vector 23h needs bytes 118h through 11Fh.
    cpu.idtr.limit = 0x011E;
    check_fault(validate(&cpu, &memory, VECTOR, false), false);
}

#[test]
fn interrupt_gate_validation_checks_software_int_dpl_but_exceptions_bypass_it() {
    for kind in [0x86, 0x87] {
        for cpl in 0..=3 {
            for dpl in 0..=3 {
                let access = kind | (dpl << 5);
                let (mut cpu, memory) = fixture(VECTOR, access);
                cpu.cpl = cpl;
                let expected = (0x3456, 0x0018, access);
                assert_eq!(validate(&cpu, &memory, VECTOR, false).unwrap(), expected);
                let result = validate(&cpu, &memory, VECTOR, true);
                if cpl > dpl {
                    check_fault(result, false);
                } else {
                    assert_eq!(result.unwrap(), expected);
                }
            }
        }
    }
}

#[test]
fn interrupt_gate_validation_checks_type_then_software_dpl_then_presence() {
    for access in [0x00, 0x02, 0x04, 0x16, 0x17, 0x82, 0x84, 0x96, 0x97] {
        let (cpu, memory) = fixture(VECTOR, access);
        for software in [false, true] {
            check_fault(validate(&cpu, &memory, VECTOR, software), false);
        }
    }
    for access in [0x06, 0x07] {
        let (cpu, memory) = fixture(VECTOR, access);
        check_fault(validate(&cpu, &memory, VECTOR, true), false);
        check_fault(validate(&cpu, &memory, VECTOR, false), true);
    }
}

#[test]
fn interrupt_gate_validation_requires_backing_memory_for_the_idt_entry() {
    let (cpu, mut memory) = fixture(VECTOR, 0xE6);
    let address = IDT_BASE + 0x0118;
    for available in (0..8).rev() {
        memory.truncate(address + available);
        assert!(
            matches!(
                validate(&cpu, &memory, VECTOR, false),
                Err(CpuError::MemoryError(_))
            ),
            "available={available}"
        );
    }
}
