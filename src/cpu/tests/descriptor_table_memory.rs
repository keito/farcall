use super::super::{SegmentState, protected_mode::SegmentDescriptor};
use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

// Install caches directly, independently of segment loading and PE transitions.
// Every six-byte operand fits within its segment, except the explicit test
// whose starting offset already exceeds the limit. These tests do not choose
// a policy for segment-crossing operands or partial stores on a limit fault.
const START_IP: u16 = 0x0100;
const OFFSET: u16 = 0x0201;
const INPUT: [u8; 6] = [0x34, 0x12, 0xEF, 0xCD, 0xAB, 0x42];
const STORED: [[u8; 6]; 2] = [
    [0x5A, 0xA5, 0x56, 0x34, 0x12, 0xFF],
    [0xA5, 0x5A, 0x21, 0x43, 0x65, 0xFF],
];

fn instruction(operation: u8, prefixes: &[u8], use_bp: bool) -> Vec<u8> {
    let mut bytes = prefixes.to_vec();
    if use_bp {
        // [BP+1], with BP=0200h, defaults to SS.
        bytes.extend_from_slice(&[0x0F, 0x01, 0x46 | operation << 3, 0x01]);
    } else {
        // [0201h] defaults to DS.
        bytes.extend_from_slice(&[0x0F, 0x01, 0x06 | operation << 3, 0x01, 0x02]);
    }
    bytes
}

fn setup(bytes: &[u8], segment: SegmentReg, cache: Option<(u32, u16, u8)>) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0xA55A, 0x2345, 0x3456, 0x4567, 0x0800, 0x0200, 0x5678, 0x6789,
    ];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x0028);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x0030);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x0038);
    let state = match segment {
        SegmentReg::Cs => &mut cpu.cs,
        SegmentReg::Ds => &mut cpu.ds,
        SegmentReg::Es => &mut cpu.es,
        SegmentReg::Ss => &mut cpu.ss,
    };
    *state = match cache {
        Some((base, limit, access)) => SegmentState::from_protected_mode_descriptor(
            state.value,
            SegmentDescriptor {
                base,
                limit,
                access,
            },
        ),
        None => SegmentState::from_null_segment(state.value),
    };
    cpu.ip = START_IP;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFFE;
    cpu.gdtr.base = 0x123456;
    cpu.gdtr.limit = 0xA55A;
    cpu.idtr.base = 0x654321;
    cpu.idtr.limit = 0x5AA5;

    let mut memory = vec![0xCC; 0x50000];
    let code = cpu.cs.cache.as_ref().unwrap().base as usize + usize::from(START_IP);
    memory[code..code + bytes.len()].copy_from_slice(bytes);
    if let Some((base, _, _)) = cache {
        let address = base as usize + usize::from(OFFSET);
        memory[address..address + 6].copy_from_slice(&INPUT);
    }
    (cpu, memory)
}

fn registers(cpu: &Cpu) -> [u16; 12] {
    [
        cpu.ax,
        cpu.cx,
        cpu.dx,
        cpu.bx,
        cpu.sp,
        cpu.bp,
        cpu.si,
        cpu.di,
        cpu.segment_reg(SegmentReg::Cs),
        cpu.segment_reg(SegmentReg::Ds),
        cpu.segment_reg(SegmentReg::Es),
        cpu.segment_reg(SegmentReg::Ss),
    ]
}

fn tables(cpu: &Cpu) -> [(u32, u16); 2] {
    [
        (cpu.gdtr.base, cpu.gdtr.limit),
        (cpu.idtr.base, cpu.idtr.limit),
    ]
}

fn check_success(operation: u8, bytes: &[u8], base: u32, cpu: &mut Cpu, memory: &mut [u8]) {
    let saved = registers(cpu);
    let flags = cpu.flags;
    let msw = cpu.msw;
    let mut expected_tables = tables(cpu);
    let mut expected_memory = memory.to_vec();
    if operation >= 2 {
        expected_tables[usize::from(operation & 1)] = (0xABCDEF, 0x1234);
    } else {
        let address = base as usize + usize::from(OFFSET);
        expected_memory[address..address + 6].copy_from_slice(&STORED[usize::from(operation)]);
    }

    assert!(matches!(cpu.step(memory).unwrap(), CpuStepResult::Continue));

    assert_eq!(
        tables(cpu),
        expected_tables,
        "only the loaded table may change"
    );
    assert_eq!(registers(cpu), saved);
    assert_eq!(cpu.flags, flags);
    assert_eq!(cpu.msw, msw);
    assert_eq!(cpu.ip, START_IP + bytes.len() as u16);
    assert!(
        memory == expected_memory,
        "only a store's six operand bytes may change"
    );
}

fn check_permission_fault(cpu: &mut Cpu, memory: &mut [u8]) {
    let saved = registers(cpu);
    let original_tables = tables(cpu);
    let original_memory = memory.to_vec();
    let flags = cpu.flags;
    let msw = cpu.msw;

    assert!(matches!(
        cpu.step(memory).unwrap(),
        CpuStepResult::Interrupt {
            vector: 13,
            restart_ip: START_IP
        }
    ));

    assert_eq!(cpu.ip, START_IP, "restart at the first prefix");
    assert_eq!(registers(cpu), saved);
    assert_eq!(tables(cpu), original_tables);
    assert_eq!(cpu.flags, flags);
    assert_eq!(cpu.msw, msw);
    // Access is denied before the operand transfer; this does not assert
    // atomic stores when a later byte crosses a segment boundary.
    assert!(memory == original_memory);
}

#[test]
fn descriptor_table_instructions_use_cached_bases_for_default_segments_and_overrides() {
    let forms: &[(&[u8], SegmentReg, bool)] = &[
        (&[], SegmentReg::Ds, false),
        (&[], SegmentReg::Ss, true),
        (&[0x26], SegmentReg::Es, false),
        (&[0x2E], SegmentReg::Cs, false),
        (&[0x36], SegmentReg::Ss, false),
        (&[0x3E], SegmentReg::Ds, true),
        (&[0x26, 0x3E], SegmentReg::Ds, false),
        (&[0x3E, 0x26], SegmentReg::Es, false),
    ];
    for operation in 0..4 {
        for &(prefixes, segment, use_bp) in forms {
            for base in [0x30000, 0x23457] {
                let bytes = instruction(operation, prefixes, use_bp);
                let (mut cpu, mut memory) = setup(&bytes, segment, Some((base, 0xFFFF, 0x93)));
                check_success(operation, &bytes, base, &mut cpu, &mut memory);
            }
        }
    }
}

fn check_access(operation: u8, access: u8, allowed: bool) {
    for (prefixes, segment) in [
        (&[0x26, 0x3E][..], SegmentReg::Ds),
        (&[0x3E, 0x26][..], SegmentReg::Es),
    ] {
        let bytes = instruction(operation, prefixes, false);
        // Expand-down data operands are above their limit; all others fit
        // below theirs. Permission failures are independent of limit checks.
        let limit = if access & 0x1C == 0x14 {
            0x0100
        } else {
            0xFFFF
        };
        let (mut cpu, mut memory) = setup(&bytes, segment, Some((0x30000, limit, access)));
        if allowed {
            check_success(operation, &bytes, 0x30000, &mut cpu, &mut memory);
        } else {
            check_permission_fault(&mut cpu, &mut memory);
        }
    }
}

#[test]
fn lgdt_and_lidt_accept_read_only_data_and_readable_code() {
    for operation in [2, 3] {
        // Read-only/writable data, including expand-down; readable code,
        // including conforming code.
        for access in [0x91, 0x93, 0x95, 0x97, 0x9B, 0x9F] {
            check_access(operation, access, true);
        }
    }
}

#[test]
fn lgdt_and_lidt_reject_execute_only_code_with_prefixed_restart_ip() {
    for operation in [2, 3] {
        for access in [0x99, 0x9D] {
            check_access(operation, access, false);
        }
    }
}

#[test]
fn sgdt_and_sidt_accept_writable_data() {
    for operation in [0, 1] {
        for access in [0x93, 0x97] {
            check_access(operation, access, true);
        }
    }
}

#[test]
fn sgdt_and_sidt_reject_read_only_data_and_all_code_with_prefixed_restart_ip() {
    for operation in [0, 1] {
        for access in [0x91, 0x95, 0x99, 0x9B, 0x9D, 0x9F] {
            check_access(operation, access, false);
        }
    }
}

#[test]
fn descriptor_table_instructions_reject_unusable_operand_segments() {
    for operation in 0..4 {
        for (prefixes, segment) in [
            (&[0x26, 0x3E][..], SegmentReg::Ds),
            (&[0x3E, 0x26][..], SegmentReg::Es),
        ] {
            let bytes = instruction(operation, prefixes, false);
            let (mut cpu, mut memory) = setup(&bytes, segment, None);
            check_permission_fault(&mut cpu, &mut memory);
        }
    }
}

#[test]
fn descriptor_table_instructions_reject_starting_offsets_beyond_the_cached_limit() {
    for operation in 0..4 {
        let bytes = instruction(operation, &[0x26, 0x3E], false);
        let (mut cpu, mut memory) = setup(&bytes, SegmentReg::Ds, Some((0x30000, 0x0200, 0x93)));
        check_permission_fault(&mut cpu, &mut memory);
    }
}
