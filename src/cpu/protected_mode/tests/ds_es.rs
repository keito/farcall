use super::super::{Cpu, SegmentDescriptor};
use crate::cpu::{CpuError, CpuFault, CpuModel};
use crate::memory::MemoryError;
use crate::registers::SegmentReg;

// DS/ES candidate validation: Intel 80286/80287 PRM (1987), PDF page 269,
// printed B-61. Check type and privilege before presence. Readable conforming
// code bypasses the CPL/RPL checks; null selectors are accepted.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=269
// These helper tests do not install caches, set accessed bits, or deliver
// exceptions. Descriptor fetches use supported GDT addresses below 1 MiB.

fn setup(access: u8) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.gdtr.base = 0x20000;
    cpu.gdtr.limit = 0x000F;
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x5000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.sp = 0x0800;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFFF;
    let mut memory = vec![0xCC; 0x20010];
    memory[0x20008..0x20010].copy_from_slice(&[0x34, 0x12, 0xEF, 0xCD, 0xAB, access, 0, 0]);
    (cpu, memory)
}

fn assert_candidate(result: Result<Option<SegmentDescriptor>, CpuError>, access: u8) {
    let descriptor = result
        .unwrap_or_else(|error| panic!("access={access:02X}: {error}"))
        .expect("a non-null selector must return a descriptor");
    assert_eq!(
        (descriptor.base, descriptor.limit, descriptor.access),
        (0xABCDEF, 0x1234, access)
    );
}

#[test]
fn ds_es_type_privilege_and_presence_checks_cover_all_access_bytes() {
    // Literal matrices of allowed (CPL,RPL) pairs for DPL 0,1,2,3.
    // Bit index = CPL*4 + RPL. These distinguish both privilege checks.
    let allowed_pairs = [0x0001u16, 0x0033, 0x0777, 0xFFFF];
    let (mut cpu, mut memory) = setup(0);
    for access in 0..=255u8 {
        memory[0x2000D] = access;
        let dpl = usize::from((access >> 5) & 3);
        for cpl in 0..=3u8 {
            cpu.cpl = cpl;
            for rpl in 0..=3u16 {
                let selector = 0x0008 | rpl;
                let allowed = match access & 0x1F {
                    // Data (read-only/writable, expand-up/down, A=0/1) or
                    // readable nonconforming code.
                    0x10..=0x17 | 0x1A | 0x1B => {
                        allowed_pairs[dpl] & (1 << (u16::from(cpl) * 4 + rpl)) != 0
                    }
                    0x1E | 0x1F => true, // Readable conforming code.
                    _ => false,          // System descriptors and execute-only code.
                };
                let result = cpu.validate_ds_es_load(&memory, selector);
                if !allowed {
                    assert!(
                        matches!(
                            result,
                            Err(CpuError::Fault(CpuFault::GeneralProtection(0x0008)))
                        ),
                        "access={access:02X}, CPL={cpl}, RPL={rpl}: type/privilege failure precedes presence"
                    );
                } else if access & 0x80 == 0 {
                    assert!(
                        matches!(
                            result,
                            Err(CpuError::Fault(CpuFault::SegmentNotPresent(0x0008)))
                        ),
                        "access={access:02X}, CPL={cpl}, RPL={rpl}: report #NP with RPL cleared"
                    );
                } else {
                    assert_candidate(result, access);
                }
            }
        }
    }
}

#[test]
fn ds_es_null_selectors_are_accepted_at_every_cpl_without_memory_access() {
    let (mut cpu, _) = setup(0x92);
    cpu.gdtr.base = 0xFFFFFF; // Would hit the unsupported-address guard if used.
    cpu.gdtr.limit = 0;
    for cpl in 0..=3 {
        cpu.cpl = cpl;
        for selector in 0..=3 {
            assert!(matches!(cpu.validate_ds_es_load(&[], selector), Ok(None)));
        }
    }
}

#[test]
fn ds_es_table_limit_fault_preserves_the_selector_index_and_clears_rpl() {
    let (mut cpu, _) = setup(0x92);
    cpu.gdtr.base = 0xFFFFFF;
    cpu.gdtr.limit = 0;
    for selector in [0x0008u16, 0x000B, 0x0010, 0xFFFB] {
        assert!(
            matches!(cpu.validate_ds_es_load(&[], selector),
                Err(CpuError::Fault(CpuFault::GeneralProtection(code))) if code == selector & 0xFFFC),
            "selector={selector:04X}: table bounds win before physical-address or host-memory checks"
        );
    }
}

#[test]
fn ds_es_truncated_descriptor_remains_a_host_memory_error() {
    for available in 0..8 {
        let (mut cpu, mut memory) = setup(0xF2); // DPL=3 writable data.
        cpu.cpl = 3;
        memory.truncate(0x20008 + available);
        for selector in 0x0008..=0x000B {
            assert!(
                matches!(
                    cpu.validate_ds_es_load(&memory, selector),
                    Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
                ),
                "available={available}, selector={selector:04X}: host errors must not become guest faults"
            );
        }
    }
}

#[test]
fn ds_es_validation_does_not_load_segments_or_set_descriptor_accessed_bits() {
    let (cpu, memory) = setup(0x92); // Accessed bit clear.
    let before_segments = [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss].map(|state| {
        let cache = state.cache.as_ref().unwrap();
        (state.value, cache.base, cache.limit, cache.access)
    });
    let before_registers = [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ];
    let before_state = (
        cpu.ip,
        cpu.flags,
        cpu.msw,
        cpu.cpl,
        cpu.gdtr.base,
        cpu.gdtr.limit,
        cpu.idtr.base,
        cpu.idtr.limit,
    );
    let original_memory = memory.clone();

    assert_candidate(cpu.validate_ds_es_load(&memory, 0x0008), 0x92);

    assert_eq!(
        [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss].map(|state| {
            let cache = state.cache.as_ref().unwrap();
            (state.value, cache.base, cache.limit, cache.access)
        }),
        before_segments
    );
    assert_eq!(
        [
            cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di
        ],
        before_registers
    );
    assert_eq!(
        (
            cpu.ip,
            cpu.flags,
            cpu.msw,
            cpu.cpl,
            cpu.gdtr.base,
            cpu.gdtr.limit,
            cpu.idtr.base,
            cpu.idtr.limit
        ),
        before_state
    );
    assert!(memory == original_memory);
}
