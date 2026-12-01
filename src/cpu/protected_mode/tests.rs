use super::{Cpu, DescriptorLookupError, SegmentDescriptor, SegmentLoadError};
use crate::registers::SegmentReg;
use crate::{cpu::CpuModel, memory::MemoryError};

// Intel 80286/80287 PRM (1987), PDF page 269, printed B-61:
// null selectors are accepted for DS/ES; system and execute-only descriptors
// fail the type check; data/nonconforming code require sufficient DPL;
// readable conforming code bypasses privilege checks. Presence is checked last.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=269
// These tests validate candidates only: they do not install segment caches,
// set descriptor accessed bits, or deliver protected-mode exceptions.
// All descriptor fetches stay within the currently supported 20-bit range.

fn segment_snapshots(cpu: &Cpu) -> [(u16, Option<(u32, u16, u8)>); 4] {
    [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss].map(|state| {
        (
            state.value,
            state
                .cache
                .as_ref()
                .map(|cache| (cache.base, cache.limit, cache.access)),
        )
    })
}

fn setup(access: u8) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.gdtr.base = 0x20000;
    cpu.gdtr.limit = 0x000F;
    cpu.set_segment_reg(SegmentReg::Cs, 0x1000);
    cpu.set_segment_reg(SegmentReg::Ds, 0x4000);
    cpu.set_segment_reg(SegmentReg::Es, 0x5000);
    cpu.set_segment_reg(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.sp = 0x0800;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFFE;
    let mut memory = vec![0xCC; 0x20010];
    memory[0x20008..0x20010].copy_from_slice(&[0x34, 0x12, 0xEF, 0xCD, 0xAB, access, 0, 0]);
    (cpu, memory)
}

fn assert_candidate(result: Result<Option<SegmentDescriptor>, SegmentLoadError>, access: u8) {
    let descriptor = result
        .unwrap_or_else(|error| panic!("access={access:02X}: {error}"))
        .unwrap_or_else(|| panic!("access={access:02X}: non-null selector became null"));
    assert_eq!(
        (descriptor.base, descriptor.limit, descriptor.access),
        (0xABCDEF, 0x1234, access)
    );
}

fn assert_gp(
    result: Result<Option<SegmentDescriptor>, SegmentLoadError>,
    selector: u16,
    access: u8,
    cpl: u8,
) {
    assert!(
        matches!(result, Err(SegmentLoadError::GeneralProtection { selector: actual }) if actual == selector),
        "access={access:02X}, selector={selector:04X}, CPL={cpl}: expected general protection"
    );
}

// Bits describe allowed (CPL,RPL) pairs, indexed as CPL*4+RPL. Explicit
// matrices check both comparisons and their equality boundaries independently.
const PRIVILEGE_CASES: [(u8, u16); 4] = [(0, 0x0001), (1, 0x0033), (2, 0x0777), (3, 0xFFFF)];

#[test]
fn ds_es_present_ldt_descriptor_is_rejected_even_when_privileges_match() {
    let (cpu, memory) = setup(0x82); // P=1, S=0, type=2 (LDT), DPL=0.
    assert_gp(cpu.validate_ds_es_load(&memory, 0x0008, 0), 0x0008, 0x82, 0);
}

#[test]
fn ds_es_all_system_descriptor_types_are_rejected_before_presence_checks() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for dpl in [0x00, 0x20, 0x40, 0x60] {
            for kind in 0x00..=0x0F {
                // S=0, including gates with executable-like bits.
                let access = present | dpl | kind;
                memory[0x2000D] = access;
                for cpl in 0..=3 {
                    for rpl in 0..=3 {
                        let selector = 0x0008 | rpl;
                        assert_gp(
                            cpu.validate_ds_es_load(&memory, selector, cpl),
                            selector,
                            access,
                            cpl,
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn ds_es_data_segments_accept_exactly_the_allowed_cpl_rpl_combinations() {
    let (cpu, mut memory) = setup(0);
    for (dpl, allowed_pairs) in PRIVILEGE_CASES {
        for kind in 0x10..=0x17 {
            // Read-only/writable, expand-up/down, A=0/1.
            let access = 0x80 | (dpl << 5) | kind;
            memory[0x2000D] = access;
            for cpl in 0..=3 {
                for rpl in 0..=3 {
                    let selector = 0x0008 | rpl;
                    let result = cpu.validate_ds_es_load(&memory, selector, cpl);
                    if allowed_pairs & (1 << (u16::from(cpl) * 4 + rpl)) != 0 {
                        assert_candidate(result, access);
                    } else {
                        assert_gp(result, selector, access, cpl);
                    }
                }
            }
        }
    }
}

#[test]
fn ds_es_readable_nonconforming_code_uses_both_privilege_checks() {
    let (cpu, mut memory) = setup(0);
    for (dpl, allowed_pairs) in PRIVILEGE_CASES {
        for kind in [0x1A, 0x1B] {
            let access = 0x80 | (dpl << 5) | kind;
            memory[0x2000D] = access;
            for cpl in 0..=3 {
                for rpl in 0..=3 {
                    let selector = 0x0008 | rpl;
                    let result = cpu.validate_ds_es_load(&memory, selector, cpl);
                    if allowed_pairs & (1 << (u16::from(cpl) * 4 + rpl)) != 0 {
                        assert_candidate(result, access);
                    } else {
                        assert_gp(result, selector, access, cpl);
                    }
                }
            }
        }
    }
}

#[test]
fn ds_es_readable_conforming_code_is_independent_of_cpl_and_rpl() {
    let (cpu, mut memory) = setup(0);
    for dpl in 0..=3 {
        for kind in [0x1E, 0x1F] {
            let access = 0x80 | (dpl << 5) | kind;
            memory[0x2000D] = access;
            for cpl in 0..=3 {
                for rpl in 0..=3 {
                    assert_candidate(cpu.validate_ds_es_load(&memory, 0x0008 | rpl, cpl), access);
                }
            }
        }
    }
}

#[test]
fn ds_es_execute_only_code_is_rejected_regardless_of_conformance_or_presence() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for dpl in 0..=3 {
            for kind in [0x18, 0x19, 0x1C, 0x1D] {
                let access = present | (dpl << 5) | kind;
                memory[0x2000D] = access;
                for cpl in 0..=3 {
                    for rpl in 0..=3 {
                        let selector = 0x0008 | rpl;
                        assert_gp(
                            cpu.validate_ds_es_load(&memory, selector, cpl),
                            selector,
                            access,
                            cpl,
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn ds_es_valid_types_at_allowed_privilege_report_segment_not_present() {
    let (cpu, mut memory) = setup(0);
    for kind in [0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x1A, 0x1B] {
        let access = 0x60 | kind; // P=0, DPL=3; all CPL/RPL combinations allowed.
        memory[0x2000D] = access;
        for cpl in 0..=3 {
            for rpl in 0..=3 {
                let selector = 0x0008 | rpl;
                assert!(
                    matches!(cpu.validate_ds_es_load(&memory, selector, cpl),
                    Err(SegmentLoadError::SegmentNotPresent { selector: actual }) if actual == selector),
                    "access={access:02X}, selector={selector:04X}, CPL={cpl}"
                );
            }
        }
    }
    // Even DPL=0 conforming code reaches the presence check at CPL/RPL=3.
    for access in [0x1E, 0x1F] {
        memory[0x2000D] = access;
        assert!(matches!(
            cpu.validate_ds_es_load(&memory, 0x000B, 3),
            Err(SegmentLoadError::SegmentNotPresent { selector: 0x000B })
        ));
    }
}

#[test]
fn ds_es_privilege_failure_precedes_not_present_for_data_and_nonconforming_code() {
    let (cpu, mut memory) = setup(0);
    for kind in [0x10, 0x12, 0x16, 0x1A, 0x1B] {
        for (dpl, cpl, rpl) in [
            (0, 1, 0),
            (0, 0, 1),
            (1, 2, 1),
            (1, 1, 2),
            (2, 3, 0),
            (2, 0, 3),
        ] {
            let access = (dpl << 5) | kind; // P=0 as well as insufficient privilege.
            memory[0x2000D] = access;
            let selector = 0x0008 | rpl;
            assert_gp(
                cpu.validate_ds_es_load(&memory, selector, cpl),
                selector,
                access,
                cpl,
            );
        }
    }
}

#[test]
fn ds_es_null_selectors_are_accepted_at_every_cpl_without_memory_access() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.gdtr.base = 0xFFFFFF; // Would trigger the temporary addressing guard if used.
    cpu.gdtr.limit = 0;
    for selector in 0..=3 {
        for cpl in 0..=3 {
            assert!(matches!(
                cpu.validate_ds_es_load(&[], selector, cpl),
                Ok(None)
            ));
        }
    }
}

#[test]
fn ds_es_validation_preserves_lookup_errors_and_original_selector() {
    let (mut cpu, _) = setup(0x92);
    cpu.gdtr.base = 0xFFFFFF;
    cpu.gdtr.limit = 0;
    for selector in [0x0004, 0x0007, 0x000C, 0xFFFF] {
        assert!(matches!(cpu.validate_ds_es_load(&[], selector, 0),
            Err(SegmentLoadError::DescriptorLookup(DescriptorLookupError::LdtNotImplemented(actual))) if actual == selector));
    }
    for selector in [0x0008, 0x000B, 0x0010, 0xFFFB] {
        assert!(matches!(cpu.validate_ds_es_load(&[], selector, 0),
            Err(SegmentLoadError::DescriptorLookup(DescriptorLookupError::OutsideGdtLimit(actual))) if actual == selector));
    }
}

#[test]
fn ds_es_validation_propagates_truncated_descriptor_host_memory_errors() {
    for available in 0..8 {
        let (cpu, mut memory) = setup(0x92);
        memory.truncate(0x20008 + available);
        assert!(
            matches!(
                cpu.validate_ds_es_load(&memory, 0x0008, 0),
                Err(SegmentLoadError::DescriptorLookup(
                    DescriptorLookupError::Memory(MemoryError::OutOfBoundsAccess(_))
                ))
            ),
            "available={available}"
        );
    }
}

#[test]
fn ds_es_validation_returns_candidate_without_loading_segments_or_setting_accessed_bit() {
    let (cpu, memory) = setup(0x92); // Accessed bit starts clear.
    let original_memory = memory.clone();
    let before = (
        segment_snapshots(&cpu),
        cpu.ip,
        cpu.sp,
        cpu.flags,
        cpu.msw,
        cpu.gdtr.base,
        cpu.gdtr.limit,
        cpu.idtr.base,
        cpu.idtr.limit,
    );

    assert_candidate(cpu.validate_ds_es_load(&memory, 0x0008, 0), 0x92);

    assert_eq!(
        (
            segment_snapshots(&cpu),
            cpu.ip,
            cpu.sp,
            cpu.flags,
            cpu.msw,
            cpu.gdtr.base,
            cpu.gdtr.limit,
            cpu.idtr.base,
            cpu.idtr.limit
        ),
        before
    );
    assert!(memory == original_memory);
}

mod ss;
