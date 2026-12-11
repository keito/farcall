use super::*;

fn assert_gp(result: Result<SegmentDescriptor, CpuError>, error_code: u16) {
    assert!(
        matches!(&result, Err(CpuError::Fault(CpuFault::GeneralProtection(code))) if *code == error_code),
        "expected #GP({error_code:04X}), got {:?}",
        result.as_ref().err()
    );
}

#[test]
fn iret_stack_span_checks_the_requested_offset_and_uses_byte_counts() {
    let mut f = Fixture::new(0, 0, Table::Gdt);
    let cache = f.cpu.ss.cache.as_mut().unwrap();
    cache.access = 0x97;
    cache.limit = 0x7FFF;
    f.cpu.sp = 0x8000;
    assert!(matches!(
        f.cpu.validate_stack_span(0x7FFE, 4),
        Err(CpuFault::StackSegment(0))
    ));

    f.cpu.sp = 0x7FFE; // The helper validates its explicit offset, not current SP.
    assert!(f.cpu.validate_stack_span(0x8000, 4).is_ok());
    assert!(f.cpu.validate_stack_span(0xFFFC, 4).is_ok());
    assert!(matches!(
        f.cpu.validate_stack_span(0xFFFD, 4),
        Err(CpuFault::StackSegment(0))
    ));
}

#[test]
fn iret_cs_validation_covers_all_access_bytes_and_return_privilege_levels() {
    for table in [Table::Gdt, Table::Ldt] {
        // Check every target with a fixed current CPL; instruction-level tests
        // separately cover transitions from every legal old privilege level.
        for target in 0..=3 {
            let mut f = Fixture::new(0, target, table);
            for access in 0..=255u8 {
                f.set_code(access, 0xFFFF);
                let kind = access & 0x1F;
                let dpl = (access >> 5) & 3;
                let code = (0x18..=0x1F).contains(&kind);
                let conforming = (0x1C..=0x1F).contains(&kind);
                let privilege = if conforming {
                    dpl <= target
                } else {
                    dpl == target
                };
                let result = f
                    .cpu
                    .validate_iret_cs_load(f.memory.as_mut_slice(), f.return_cs, target);
                let error_code = f.return_cs & 0xFFFC;
                if !code || !privilege {
                    assert_gp(result, error_code);
                } else if access & 0x80 == 0 {
                    assert!(matches!(result,
                            Err(CpuError::Fault(CpuFault::SegmentNotPresent(code))) if code == error_code));
                } else {
                    let descriptor = result.unwrap();
                    assert_eq!(
                        (descriptor.base, descriptor.limit, descriptor.access),
                        (RETURN_CODE_BASE, 0xFFFF, access)
                    );
                }
            }
        }
    }
}

#[test]
fn iret_ss_validation_covers_all_access_bytes_rpls_and_return_privilege_levels() {
    for table in [Table::Gdt, Table::Ldt] {
        // Check every target with a fixed current CPL; instruction-level tests
        // separately cover transitions from every legal old privilege level.
        for target in 0..=3 {
            let mut f = Fixture::new(0, target, table);
            for access in 0..=255u8 {
                f.set_stack(access, 0xFFFF);
                for rpl in 0..=3 {
                    let selector = (f.return_ss & 0xFFFC) | rpl;
                    let writable_data = matches!(access & 0x1F, 0x12 | 0x13 | 0x16 | 0x17);
                    let privilege = (access >> 5) & 3 == target && rpl == u16::from(target);
                    let result = f
                        .cpu
                        .validate_ss_load(f.memory.as_mut_slice(), selector, target);
                    let error_code = selector & 0xFFFC;
                    if !writable_data || !privilege {
                        assert_gp(result, error_code);
                    } else if access & 0x80 == 0 {
                        assert!(matches!(result,
                                Err(CpuError::Fault(CpuFault::StackSegment(code))) if code == error_code));
                    } else {
                        let descriptor = result.unwrap();
                        assert_eq!(
                            (descriptor.base, descriptor.limit, descriptor.access),
                            (RETURN_STACK_BASE, 0xFFFF, access)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn iret_cs_and_ss_null_selectors_report_gp_zero_without_descriptor_memory_access() {
    let mut f = Fixture::new(0, 3, Table::Gdt);
    f.cpu.gdtr.base = 0xFFFFFF;
    for selector in 0..=3 {
        assert_gp(
            f.cpu
                .validate_iret_cs_load(&mut [][..], selector, selector as u8),
            0,
        );
        assert_gp(f.cpu.validate_ss_load(&mut [][..], selector, selector as u8), 0);
    }
}

#[test]
fn iret_validation_errors_preserve_selector_index_and_ti_but_clear_rpl() {
    for table in [Table::Gdt, Table::Ldt] {
        let mut f = Fixture::new(0, 3, table);
        f.set_table_limit((f.return_cs & 0xFFF8) + 6);
        for rpl in 0..=3 {
            let selector = (f.return_cs & 0xFFFC) | rpl;
            assert_gp(
                f.cpu.validate_iret_cs_load(&mut [][..], selector, 3),
                selector & 0xFFFC,
            );
        }

        let mut f = Fixture::new(0, 3, table);
        f.set_table_limit((f.return_ss & 0xFFF8) + 6);
        for rpl in 0..=3 {
            let selector = (f.return_ss & 0xFFFC) | rpl;
            assert_gp(
                f.cpu.validate_ss_load(&mut [][..], selector, 3),
                selector & 0xFFFC,
            );
        }
    }
}
