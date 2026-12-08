use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{Cpu, CpuError, CpuModel, CpuStepResult, SegmentState};
use crate::memory::MemoryError;
use crate::registers::SegmentReg;

use super::SegmentDescriptor;

// POP reads the old SS:SP and validates the destination selector before
// committing the load. A not-present load is restartable with the original
// machine state. Intel 80286/80287 PRM (1987), PDF pages 187 and 291:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=187
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=291
// These tests exercise step-level events, not IDT delivery or the SS interrupt shadow.

const DESTINATIONS: [SegmentReg; 3] = [SegmentReg::Es, SegmentReg::Ss, SegmentReg::Ds];

fn destination_index(destination: SegmentReg) -> usize {
    match destination {
        SegmentReg::Ds => 1,
        SegmentReg::Es => 2,
        SegmentReg::Ss => 3,
        _ => unreachable!("POP cannot load CS on the 286"),
    }
}

fn setup(destination: SegmentReg, selector: u16, access: u8) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0xA55A, 0x1234, 0x2345, 0x3456, 0x0800, 0x4567, 0x5678, 0x6789,
    ];
    for (reg, value, base, access) in [
        (SegmentReg::Cs, 0x0010, 0x10000, 0x9B),
        (SegmentReg::Ds, 0x0018, 0x20000, 0x93),
        (SegmentReg::Es, 0x0020, 0x30000, 0x93),
        (SegmentReg::Ss, 0x0028, 0x40000, 0x93),
    ] {
        cpu.set_segment_state(
            reg,
            SegmentState::from_descriptor(
                value,
                SegmentDescriptor {
                    base,
                    limit: 0xFFFF,
                    access,
                },
            ),
        );
    }
    cpu.ip = 0x0100;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFF1;
    cpu.gdtr.base = 0x50000;
    cpu.gdtr.limit = 0x002F;
    let mut memory = vec![0xCC; 0x60000];
    let opcode = match destination {
        SegmentReg::Es => 0x07,
        SegmentReg::Ss => 0x17,
        SegmentReg::Ds => 0x1F,
        _ => unreachable!(),
    };
    // A DS override must not redirect POP's implicit stack read. Faults must
    // restart at this prefix rather than at the POP opcode.
    memory[0x10100..0x10102].copy_from_slice(&[0x3E, opcode]);
    memory[0x40800..0x40802].copy_from_slice(&selector.to_le_bytes());
    // Destination entry 1: base 30003h, limit 1234h; distinct from the old SS.
    memory[0x50008..0x50010].copy_from_slice(&[0x34, 0x12, 0x03, 0x00, 0x03, access, 0, 0]);
    (cpu, memory)
}

fn assert_loaded_state(cpu: &Cpu, mut expected: CpuSnapshot, destination: SegmentReg) {
    let mut actual = CpuSnapshot::new(cpu);
    // Check the architectural accessed bit in GDT memory separately; allow
    // either representation of that bit in the destination's hidden cache.
    let index = destination_index(destination);
    for state in [&mut actual, &mut expected] {
        if let Some((_, _, access)) = &mut state.segments[index].1 {
            *access &= !1;
        }
    }
    assert_eq!(actual, expected, "POP {destination}");
}

fn assert_guest_fault(cpu: &mut Cpu, memory: &mut [u8], destination: SegmentReg, vector: u8) {
    let before = CpuSnapshot::new(cpu);
    let original_memory = memory.to_vec();
    let result = cpu
        .step(memory)
        .expect("a rejected POP must report a guest fault");
    assert!(
        matches!(result, CpuStepResult::Fault { fault, restart_ip } if fault.vector() == vector && restart_ip == before.ip),
        "POP {destination}: expected vector {vector} at the first prefix"
    );
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "POP {destination}: preserve state on fault"
    );
    assert_eq!(
        memory, original_memory,
        "POP {destination}: preserve memory on fault"
    );
}

#[test]
fn protected_pop_loads_from_old_stack_sets_accessed_and_advances_sp() {
    for destination in DESTINATIONS {
        for access in [0x92, 0x93] {
            let (mut cpu, mut memory) = setup(destination, 0x0008, access);
            let mut expected = CpuSnapshot::new(&cpu);
            expected.general[4] = 0x0802;
            expected.ip = 0x0102;
            expected.segments[destination_index(destination)] =
                (0x0008, Some((0x30003, 0x1234, access)));
            let mut expected_memory = memory.clone();
            expected_memory[0x5000D] = access | 1;

            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));

            assert_loaded_state(&cpu, expected, destination);
            assert_eq!(
                memory, expected_memory,
                "POP {destination}: only the GDT accessed bit may change"
            );
        }
    }
}

#[test]
fn protected_pop_rejected_selectors_preserve_sp_caches_and_descriptor_memory() {
    for destination in DESTINATIONS {
        let not_present = if matches!(destination, SegmentReg::Ss) {
            12
        } else {
            11
        };
        for (selector, access, vector) in [
            (0x0008, 0x12, not_present), // Valid writable data, but not present.
            (0x000B, 0x92, 13),          // RPL 3 cannot load a DPL-0 segment.
            (0x0008, 0x98, 13),          // Execute-only code cannot be loaded here.
            (0x0008, 0x82, 13),          // A system descriptor is not a data segment.
            (0x0030, 0x92, 13),          // Descriptor lies beyond the GDT limit.
        ] {
            let (mut cpu, mut memory) = setup(destination, selector, access);
            assert_guest_fault(&mut cpu, &mut memory, destination, vector);
        }
    }
}

#[test]
fn protected_pop_null_selectors_are_accepted_only_for_ds_and_es() {
    for destination in DESTINATIONS {
        for selector in 0..=3 {
            let (mut cpu, mut memory) = setup(destination, selector, 0x92);
            if matches!(destination, SegmentReg::Ss) {
                assert_guest_fault(&mut cpu, &mut memory, destination, 13);
            } else {
                let mut expected = CpuSnapshot::new(&cpu);
                expected.general[4] = 0x0802;
                expected.ip = 0x0102;
                expected.segments[destination_index(destination)] = (selector, None);
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Continue
                ));

                assert_loaded_state(&cpu, expected, destination);
                assert_eq!(
                    memory, original_memory,
                    "POP {destination}: null loads must not mark a descriptor accessed"
                );
            }
        }
    }
}

#[test]
fn protected_pop_stack_span_fault_precedes_selector_validation() {
    for destination in DESTINATIONS {
        for (sp, limit, expand_down) in [
            (0x0800, 0x07FF, false), // Neither byte is within the stack.
            (0x0800, 0x0800, false), // Only the first byte fits.
            (0xFFFF, 0xFFFF, false), // The word would wrap at 64 KiB.
            (0x0800, 0x0800, true),  // Expand-down stacks exclude the limit.
        ] {
            let (mut cpu, mut memory) = setup(destination, 0x0000, 0x92);
            cpu.sp = sp;
            let cache = cpu.ss.cache.as_mut().unwrap();
            cache.limit = limit;
            cache.access = if expand_down { 0x97 } else { 0x93 };
            // Source stack violations must raise #SS before any destination
            // selector checks, including null SS's #GP.
            assert_guest_fault(&mut cpu, &mut memory, destination, 12);
        }
    }
}

#[test]
fn protected_pop_at_fffe_wraps_sp_to_zero_after_a_successful_load() {
    for destination in DESTINATIONS {
        let (mut cpu, mut memory) = setup(destination, 0x0008, 0x92);
        cpu.sp = 0xFFFE;
        memory[0x4FFFE..0x50000].copy_from_slice(&0x0008u16.to_le_bytes());
        let mut expected = CpuSnapshot::new(&cpu);
        expected.general[4] = 0;
        expected.ip = 0x0102;
        expected.segments[destination_index(destination)] = (0x0008, Some((0x30003, 0x1234, 0x92)));
        let mut expected_memory = memory.clone();
        expected_memory[0x5000D] = 0x93;

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));

        assert_loaded_state(&cpu, expected, destination);
        assert_eq!(memory, expected_memory, "POP {destination}");
    }
}

#[test]
fn protected_pop_truncated_stack_word_preserves_sp_and_segment_caches() {
    for destination in DESTINATIONS {
        for available in 0..2 {
            let (mut cpu, mut memory) = setup(destination, 0x0008, 0x92);
            memory.truncate(0x40800 + available);
            let mut expected = CpuSnapshot::new(&cpu);
            // Host memory errors propagate after decoding; only guest faults
            // rewind IP to the first prefix.
            expected.ip = 0x0102;
            let original_memory = memory.clone();

            assert!(
                matches!(
                    cpu.step(memory.as_mut_slice()),
                    Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
                ),
                "POP {destination}, available={available}: expected a host memory error"
            );

            assert_eq!(
                CpuSnapshot::new(&cpu),
                expected,
                "POP {destination}, available={available}"
            );
            assert_eq!(
                memory, original_memory,
                "POP {destination}, available={available}"
            );
        }
    }
}
