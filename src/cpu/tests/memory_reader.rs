use super::super::{MemoryAccess, SegmentState, protected_mode::SegmentDescriptor};
use super::{Cpu, CpuError, CpuFault, CpuModel, CpuStepResult};
use crate::{memory::MemoryError, registers::SegmentReg};

mod words;

// These fixtures install caches directly to isolate memory-access checks from
// segment-loading validation. All 286 addresses stay below 1 MiB: wider physical
// addressing and A20 handling are separate work.
// Intel 80286/80287 PRM (1987), PDF page 139 (printed 7-13): data/code access;
// PDF page 188 (printed 11-2): expand-down offsets are strictly above the limit.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf

fn install(cpu: &mut Cpu, segment: SegmentReg, base: u32, limit: u16, access: u8) {
    let state = SegmentState::from_descriptor(
        0x0028,
        SegmentDescriptor {
            base,
            limit,
            access,
        },
    );
    match segment {
        SegmentReg::Cs => cpu.cs = state,
        SegmentReg::Ds => cpu.ds = state,
        SegmentReg::Es => cpu.es = state,
        SegmentReg::Ss => cpu.ss = state,
    }
}

fn assert_access_fault<T: std::fmt::Debug>(result: Result<T, CpuError>) {
    assert!(
        matches!(result, Err(CpuError::Fault(CpuFault::GeneralProtection(0)))),
        "expected a segment-access fault, got {result:?}"
    );
}

#[test]
fn memory_reader_selects_each_cached_base_instead_of_the_visible_segment() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    let mut memory = vec![0xCC; 0x50000];
    let cases = [
        (SegmentReg::Cs, 0x10000, 0x00),
        (SegmentReg::Ds, 0x20003, 0x7F),
        (SegmentReg::Es, 0x30007, 0x80),
        (SegmentReg::Ss, 0x4000F, 0xFF),
    ];
    for (segment, base, value) in cases {
        install(&mut cpu, segment, base, 0xFFFF, 0x93);
        memory[base as usize + 0x20] = value;
    }

    for (segment, _, value) in cases {
        assert_eq!(cpu.segment_reg(segment), 0x0028);
        assert_eq!(
            cpu.read_memory::<u8>(memory.as_mut_slice(), MemoryAccess::Read, segment, 0x20)
                .unwrap(),
            value
        );
    }
}

#[test]
fn memory_reader_accepts_real_mode_zero_and_last_byte_on_both_models() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let mut cpu = Cpu::new(model, 0);
        let mut memory = vec![0xCC; 0x20000];
        memory[0] = 0x12;
        memory[0x10000] = 0x34;
        memory[0x1FFFF] = 0xAB;

        assert_eq!(
            cpu.read_memory::<u8>(memory.as_mut_slice(), MemoryAccess::Read, SegmentReg::Ds, 0)
                .unwrap(),
            0x12,
            "a real-mode zero segment is usable"
        );
        cpu.set_real_mode_segment(SegmentReg::Ds, 0x1000);
        for (offset, expected) in [(0, 0x34), (0xFFFF, 0xAB)] {
            assert_eq!(
                cpu.read_memory::<u8>(
                    memory.as_mut_slice(),
                    MemoryAccess::Read,
                    SegmentReg::Ds,
                    offset
                )
                .unwrap(),
                expected
            );
        }
    }
}

#[test]
fn memory_reader_preserves_8088_twenty_bit_physical_wrapping() {
    let mut cpu = Cpu::new(CpuModel::I8088, 0);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0xFFFF);
    let mut memory = vec![0xCC; 0x100000];
    for (address, value) in [(0xFFFFF, 0x11), (0, 0x22), (0x0FFEF, 0x33)] {
        memory[address] = value;
    }
    for (offset, expected) in [(0x000F, 0x11), (0x0010, 0x22), (0xFFFF, 0x33)] {
        assert_eq!(
            cpu.read_memory::<u8>(
                memory.as_mut_slice(),
                MemoryAccess::Read,
                SegmentReg::Ds,
                offset
            )
            .unwrap(),
            expected
        );
    }
}

#[test]
fn memory_reader_rejects_null_data_caches_before_reading_memory() {
    for selector in 0..=3 {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.ds = SegmentState::from_null_segment(selector);
        cpu.es = SegmentState::from_null_segment(selector);
        for segment in [SegmentReg::Ds, SegmentReg::Es] {
            assert_access_fault(cpu.read_memory::<u8>(&mut [][..], MemoryAccess::Read, segment, 0));
        }
    }
}

#[test]
fn memory_reader_expand_up_limits_are_inclusive_for_data_and_fetches() {
    let mut memory = vec![0xA5; 0x10000];
    for (limit, offset, allowed) in [
        (0x0000, 0x0000, true),
        (0x0000, 0x0001, false),
        (0x0001, 0x0000, true),
        (0x0001, 0x0001, true),
        (0x0001, 0x0002, false),
        (0x7FFF, 0x7FFE, true),
        (0x7FFF, 0x7FFF, true),
        (0x7FFF, 0x8000, false),
        (0xFFFE, 0xFFFE, true),
        (0xFFFE, 0xFFFF, false),
        (0xFFFF, 0xFFFF, true),
    ] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        install(&mut cpu, SegmentReg::Ds, 0, limit, 0x92);
        install(&mut cpu, SegmentReg::Cs, 0, limit, 0x98);
        for (access, segment) in [
            (MemoryAccess::Read, SegmentReg::Ds),
            (MemoryAccess::Fetch, SegmentReg::Cs),
        ] {
            let result = cpu.read_memory::<u8>(memory.as_mut_slice(), access, segment, offset);
            if allowed {
                assert_eq!(result.unwrap(), 0xA5);
            } else {
                assert_access_fault(result);
            }
        }
    }
}

#[test]
fn memory_reader_expand_down_limits_exclude_the_limit_itself() {
    let mut memory = vec![0xA5; 0x10000];
    for access in [0x94, 0x95, 0x96, 0x97] {
        for (limit, offset, allowed) in [
            (0x0000, 0x0000, false),
            (0x0000, 0x0001, true),
            (0x0000, 0xFFFF, true),
            (0x0001, 0x0001, false),
            (0x0001, 0x0002, true),
            (0x7FFF, 0x7FFE, false),
            (0x7FFF, 0x7FFF, false),
            (0x7FFF, 0x8000, true),
            (0x7FFF, 0xFFFF, true),
            (0xFFFE, 0xFFFE, false),
            (0xFFFE, 0xFFFF, true),
            (0xFFFF, 0x0000, false),
            (0xFFFF, 0xFFFE, false),
            (0xFFFF, 0xFFFF, false),
        ] {
            let mut cpu = Cpu::new(CpuModel::I80286, 0);
            install(&mut cpu, SegmentReg::Ds, 0, limit, access);
            let result = cpu.read_memory::<u8>(
                memory.as_mut_slice(),
                MemoryAccess::Read,
                SegmentReg::Ds,
                offset,
            );
            if allowed {
                assert_eq!(result.unwrap(), 0xA5);
            } else {
                assert_access_fault(result);
            }
        }
    }
}

#[test]
fn memory_reader_data_permissions_cover_all_code_and_data_types() {
    let mut memory = vec![0xCC; 0x1021];
    memory[0x1020] = 0xA5;
    // Literal expectations include Accessed, ED, conforming, readable and
    // writable combinations. DPL was checked at load time, not on each read.
    for (kind, readable, writable) in [
        (0x10, true, false),
        (0x11, true, false),
        (0x12, true, true),
        (0x13, true, true),
        (0x14, true, false),
        (0x15, true, false),
        (0x16, true, true),
        (0x17, true, true),
        (0x18, false, false),
        (0x19, false, false),
        (0x1A, true, false),
        (0x1B, true, false),
        (0x1C, false, false),
        (0x1D, false, false),
        (0x1E, true, false),
        (0x1F, true, false),
    ] {
        for dpl in [0x00, 0x20, 0x40, 0x60] {
            let mut cpu = Cpu::new(CpuModel::I80286, 0);
            // Limit 0010h for ED data, FFFFh otherwise: offset 0020h is valid.
            let limit = if matches!(kind, 0x14..=0x17) {
                0x0010
            } else {
                0xFFFF
            };
            install(&mut cpu, SegmentReg::Ds, 0x1000, limit, 0x80 | dpl | kind);
            for (access, allowed) in [
                (MemoryAccess::Read, readable),
                (MemoryAccess::Write, writable),
            ] {
                // Write is presently an access-check mode on this reader;
                // these assertions do not claim that it performs a store.
                let result = cpu.read_memory::<u8>(memory.as_mut_slice(), access, SegmentReg::Ds, 0x20);
                if allowed {
                    assert_eq!(
                        result.unwrap(),
                        0xA5,
                        "access byte={:02X}",
                        0x80 | dpl | kind
                    );
                } else {
                    assert_access_fault(result);
                }
            }
        }
    }
}

#[test]
fn memory_reader_fetch_accepts_execute_only_code_and_real_mode_cs() {
    let mut memory = [0x90];
    for access in [0x98, 0x99, 0x9A, 0x9B, 0x9C, 0x9D, 0x9E, 0x9F] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        install(&mut cpu, SegmentReg::Cs, 0, 0xFFFF, access);
        assert_eq!(
            cpu.read_memory::<u8>(memory.as_mut_slice(), MemoryAccess::Fetch, SegmentReg::Cs, 0)
                .unwrap(),
            0x90
        );
    }
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let cpu = Cpu::new(model, 0);
        assert_eq!(
            cpu.read_memory::<u8>(memory.as_mut_slice(), MemoryAccess::Fetch, SegmentReg::Cs, 0)
                .unwrap(),
            0x90,
            "ordinary real-mode CS uses writable data access rights"
        );
    }
}

#[test]
fn memory_reader_conforming_code_uses_an_upper_limit_not_expand_down_rules() {
    let mut memory = [0xA5; 0x22];
    for access in [0x9E, 0x9F] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        install(&mut cpu, SegmentReg::Cs, 0, 0x20, access);
        for offset in [0, 0x20] {
            assert_eq!(
                cpu.read_memory::<u8>(
                    memory.as_mut_slice(),
                    MemoryAccess::Read,
                    SegmentReg::Cs,
                    offset
                )
                .unwrap(),
                0xA5
            );
        }
        assert_access_fault(cpu.read_memory::<u8>(
            memory.as_mut_slice(),
            MemoryAccess::Read,
            SegmentReg::Cs,
            0x21,
        ));
    }
}

#[test]
fn memory_reader_reports_missing_backing_memory_without_panicking() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    install(&mut cpu, SegmentReg::Ds, 0x10, 0xFFFF, 0x92);
    for memory in [&mut [][..], &mut [0xCC; 0x20][..]] {
        assert!(matches!(
            cpu.read_memory::<u8>(memory, MemoryAccess::Read, SegmentReg::Ds, 0x10),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));
    }
    let mut memory = [0xCC; 0x21];
    memory[0x20] = 0xA5;
    assert_eq!(
        cpu.read_memory::<u8>(memory.as_mut_slice(), MemoryAccess::Read, SegmentReg::Ds, 0x10)
            .unwrap(),
        0xA5,
        "the addressed byte alone needs to be backed"
    );
}

#[test]
fn memory_reader_rejects_invalid_access_before_touching_backing_memory() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    install(&mut cpu, SegmentReg::Ds, 0x1000, 0, 0x92);
    assert_access_fault(cpu.read_memory::<u8>(&mut [][..], MemoryAccess::Read, SegmentReg::Ds, 1));
    install(&mut cpu, SegmentReg::Cs, 0x1000, 0xFFFF, 0x98);
    assert_access_fault(cpu.read_memory::<u8>(&mut [][..], MemoryAccess::Read, SegmentReg::Cs, 0));
    install(&mut cpu, SegmentReg::Ds, 0x1000, 0xFFFF, 0x90);
    assert_access_fault(cpu.read_memory::<u8>(&mut [][..], MemoryAccess::Write, SegmentReg::Ds, 0));
    cpu.cs = SegmentState::from_null_segment(0);
    assert_access_fault(cpu.read_memory::<u8>(&mut [][..], MemoryAccess::Fetch, SegmentReg::Cs, 0));
}

#[test]
fn mov_al_moffs_uses_cached_bases_with_default_ds_and_every_segment_override() {
    for (prefix, expected) in [
        (None, 0x7Fu8),
        (Some(0x3E), 0x7F),
        (Some(0x2E), 0x00),
        (Some(0x26), 0x80),
        (Some(0x36), 0xFF),
    ] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        let mut memory = vec![0xCC; 0x50000];
        for (segment, base, value) in [
            (SegmentReg::Cs, 0x10000, 0x00),
            (SegmentReg::Ds, 0x20000, 0x7F),
            (SegmentReg::Es, 0x30000, 0x80),
            (SegmentReg::Ss, 0x40000, 0xFF),
        ] {
            install(&mut cpu, segment, base, 0xFFFF, 0x93);
            memory[base as usize + 0x200] = value;
        }
        let mut instruction = Vec::new();
        if let Some(prefix) = prefix {
            instruction.push(prefix);
        }
        instruction.extend_from_slice(&[0xA0, 0x00, 0x02]);
        memory[0x10100..0x10100 + instruction.len()].copy_from_slice(&instruction);
        let original_memory = memory.clone();
        cpu.ip = 0x100;
        cpu.ax = 0x5A99;
        cpu.flags = 0x0FD7;

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));

        assert_eq!(cpu.ax, 0x5A00 | u16::from(expected));
        assert_eq!(cpu.ip, 0x100 + instruction.len() as u16);
        assert_eq!(cpu.flags, 0x0FD7);
        assert!(memory == original_memory);
        for segment in [
            SegmentReg::Cs,
            SegmentReg::Ds,
            SegmentReg::Es,
            SegmentReg::Ss,
        ] {
            assert_eq!(cpu.segment_reg(segment), 0x0028);
        }
    }
}
