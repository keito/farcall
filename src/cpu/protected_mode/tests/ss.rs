use super::{
    Cpu, CpuModel, DescriptorLookupError, MemoryError, SegmentDescriptor, SegmentLoadError,
    assert_candidate, assert_gp, setup,
};

// Intel 80286/80287 PRM (1987), PDF page 282, printed B-74: SS requires
// non-null selector, RPL=CPL, writable data, DPL=CPL, and finally presence.
// A not-present valid stack raises #SS(selector); earlier violations raise #GP.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=282
// Like the DS/ES tests, these validate candidates without loading registers,
// setting accessed bits, or delivering protected-mode exceptions. Successful
// descriptor fetches remain below 1 MiB; the temporary address guard is intact.

#[test]
fn ss_present_writable_data_requires_exact_dpl_cpl_rpl_equality() {
    let (cpu, mut memory) = setup(0);
    let accepted = [(0, 0, 0), (1, 1, 1), (2, 2, 2), (3, 3, 3)];
    for kind in [0x12, 0x13, 0x16, 0x17] {
        // Expand up/down, accessed clear/set.
        for dpl in 0..=3 {
            let access = 0x80 | (dpl << 5) | kind;
            memory[0x2000D] = access;
            for cpl in 0..=3 {
                for rpl in 0..=3u8 {
                    let selector = 0x0008 | u16::from(rpl);
                    let result = cpu.validate_ss_load(&memory, selector, cpl);
                    if accepted.contains(&(dpl, cpl, rpl)) {
                        assert_candidate(result.map(Some), access);
                    } else {
                        assert_gp(result.map(Some), selector, access, cpl);
                    }
                }
            }
        }
    }
}

#[test]
fn ss_read_only_data_is_rejected_even_with_matching_privilege_levels() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for dpl in 0..=3u8 {
            for kind in [0x10, 0x11, 0x14, 0x15] {
                let access = present | (dpl << 5) | kind;
                memory[0x2000D] = access;
                let selector = 0x0008 | u16::from(dpl);
                assert_gp(
                    cpu.validate_ss_load(&memory, selector, dpl).map(Some),
                    selector,
                    access,
                    dpl,
                );
            }
        }
    }
}

#[test]
fn ss_all_code_types_are_rejected_including_readable_conforming_code() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for dpl in 0..=3u8 {
            for kind in 0x18..=0x1F {
                let access = present | (dpl << 5) | kind;
                memory[0x2000D] = access;
                let selector = 0x0008 | u16::from(dpl);
                assert_gp(
                    cpu.validate_ss_load(&memory, selector, dpl).map(Some),
                    selector,
                    access,
                    dpl,
                );
            }
        }
    }
}

#[test]
fn ss_system_descriptors_are_rejected_before_presence_checks() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for dpl in 0..=3u8 {
            for kind in 0x00..=0x0F {
                let access = present | (dpl << 5) | kind;
                memory[0x2000D] = access;
                let selector = 0x0008 | u16::from(dpl);
                assert_gp(
                    cpu.validate_ss_load(&memory, selector, dpl).map(Some),
                    selector,
                    access,
                    dpl,
                );
            }
        }
    }
}

#[test]
fn ss_not_present_writable_data_reports_stack_fault_instead_of_segment_not_present() {
    let (cpu, mut memory) = setup(0);
    for kind in [0x12, 0x13, 0x16, 0x17] {
        for cpl in 0..=3u8 {
            let access = (cpl << 5) | kind; // P=0, with all other checks satisfied.
            memory[0x2000D] = access;
            let selector = 0x0008 | u16::from(cpl);
            assert!(
                matches!(cpu.validate_ss_load(&memory, selector, cpl),
                Err(SegmentLoadError::StackSegmentFault { selector: actual }) if actual == selector),
                "access={access:02X}, selector={selector:04X}, CPL={cpl}: expected #SS"
            );
        }
    }
}

#[test]
fn ss_rpl_mismatch_in_either_direction_precedes_not_present() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for cpl in 0..=3u8 {
            let access = present | (cpl << 5) | 0x12; // DPL=CPL, writable data.
            memory[0x2000D] = access;
            for rpl in 0..=3u8 {
                if rpl == cpl {
                    continue;
                }
                let selector = 0x0008 | u16::from(rpl);
                assert_gp(
                    cpu.validate_ss_load(&memory, selector, cpl).map(Some),
                    selector,
                    access,
                    cpl,
                );
            }
        }
    }
}

#[test]
fn ss_dpl_mismatch_in_either_direction_precedes_not_present() {
    let (cpu, mut memory) = setup(0);
    for present in [0x00, 0x80] {
        for cpl in 0..=3u8 {
            let selector = 0x0008 | u16::from(cpl); // RPL=CPL.
            for dpl in 0..=3u8 {
                if dpl == cpl {
                    continue;
                }
                let access = present | (dpl << 5) | 0x12;
                memory[0x2000D] = access;
                assert_gp(
                    cpu.validate_ss_load(&memory, selector, cpl).map(Some),
                    selector,
                    access,
                    cpl,
                );
            }
        }
    }
}

#[test]
fn ss_all_null_selectors_fail_without_descriptor_or_memory_access() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.gdtr.base = 0xFFFFFF; // Any read would hit the temporary address guard.
    cpu.gdtr.limit = 0;
    for selector in 0..=3 {
        for cpl in 0..=3 {
            // The error stores a selector identifier, not yet a hardware error
            // code. Permit the raw null selector or normalized zero; stripping
            // RPL when encoding the eventual #GP error code must produce zero.
            assert!(matches!(cpu.validate_ss_load(&[], selector, cpl),
                Err(SegmentLoadError::GeneralProtection { selector: actual }) if actual & 0xFFFC == 0));
        }
    }
}

#[test]
fn ss_validation_preserves_lookup_failures_before_descriptor_checks() {
    let (mut cpu, _) = setup(0x92);
    cpu.gdtr.base = 0xFFFFFF;
    cpu.gdtr.limit = 0;
    for selector in [0x0004, 0x0007, 0x000C, 0xFFFF] {
        assert!(matches!(cpu.validate_ss_load(&[], selector, 0),
            Err(SegmentLoadError::DescriptorLookup(DescriptorLookupError::LdtNotImplemented(actual))) if actual == selector));
    }
    for selector in [0x0008, 0x000B, 0x0010, 0xFFFB] {
        assert!(matches!(cpu.validate_ss_load(&[], selector, 0),
            Err(SegmentLoadError::DescriptorLookup(DescriptorLookupError::OutsideGdtLimit(actual))) if actual == selector));
    }
}

#[test]
fn ss_validation_propagates_truncated_descriptor_host_memory_errors() {
    for available in 0..8 {
        let (cpu, mut memory) = setup(0x92);
        memory.truncate(0x20008 + available);
        assert!(
            matches!(
                cpu.validate_ss_load(&memory, 0x0008, 0),
                Err(SegmentLoadError::DescriptorLookup(
                    DescriptorLookupError::Memory(MemoryError::OutOfBoundsAccess(_))
                ))
            ),
            "available={available}"
        );
    }
}

#[test]
fn ss_validation_returns_candidate_without_changing_segments_flags_or_memory() {
    let (cpu, memory) = setup(0x92);
    let original_memory = memory.clone();
    let saved = (
        super::segment_snapshots(&cpu),
        cpu.ip,
        cpu.sp,
        cpu.flags,
        cpu.msw,
    );

    assert_candidate(cpu.validate_ss_load(&memory, 0x0008, 0).map(Some), 0x92);

    assert_eq!(
        (
            super::segment_snapshots(&cpu),
            cpu.ip,
            cpu.sp,
            cpu.flags,
            cpu.msw
        ),
        saved
    );
    assert!(
        memory == original_memory,
        "candidate validation does not set accessed bits"
    );
}

#[test]
fn descriptor_is_data_requires_s_set_and_executable_clear() {
    let data_types = [0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17];
    for attributes in [0x00, 0x20, 0x40, 0x60, 0x80, 0xA0, 0xC0, 0xE0] {
        for kind in 0x00..=0x1F {
            let access = attributes | kind;
            let descriptor = SegmentDescriptor::decode([0, 0, 0, 0, 0, access, 0, 0]);
            assert_eq!(
                descriptor.is_data(),
                data_types.contains(&kind),
                "access={access:02X}"
            );
        }
    }
}

#[test]
fn descriptor_is_writable_data_rejects_read_only_data_code_and_system_descriptors() {
    let writable_data_types = [0x12, 0x13, 0x16, 0x17];
    for attributes in [0x00, 0x20, 0x40, 0x60, 0x80, 0xA0, 0xC0, 0xE0] {
        for kind in 0x00..=0x1F {
            let access = attributes | kind;
            let descriptor = SegmentDescriptor::decode([0, 0, 0, 0, 0, access, 0, 0]);
            assert_eq!(
                descriptor.is_writable_data(),
                writable_data_types.contains(&kind),
                "access={access:02X}"
            );
        }
    }
}
