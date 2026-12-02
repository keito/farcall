use super::*;

fn set_source_stack(f: &mut Fixture, sp: u16, limit: u16, down: bool) {
    let cache = f.cpu.ss.cache.as_mut().unwrap();
    cache.limit = limit;
    cache.access = 0x93 | (f.old_level << 5) | if down { 4 } else { 0 };
    f.set_frame(sp, 2);
}

#[test]
fn iret_requires_the_initial_four_bytes_without_wrapping_or_crossing_stack_limits() {
    for (sp, limit, down) in [
        (0x0100, 0x0100, false),
        (0x0100, 0x0101, false),
        (0xFFFE, 0xFFFF, false),
        (0xFFFF, 0xFFFF, false),
        (0x7FFE, 0x7FFF, true),
        (0x7FFF, 0x7FFF, true),
        (0xFFFE, 0x7FFF, true),
        (0xFFFF, 0x7FFF, true),
    ] {
        let mut f = Fixture::new(0, 3, Table::Gdt);
        set_source_stack(&mut f, sp, limit, down);
        f.cpu.gdtr.base = 0xFFFFFF; // Must fault before touching descriptor memory.
        assert_guest_fault(&mut f, 12);
    }
}

#[test]
fn iret_rejects_lower_return_rpl_before_checking_the_complete_frame() {
    for old in 1..=3 {
        let mut f = Fixture::new(old, old - 1, Table::Gdt);
        f.set_frame(0xFFFC, 2); // Four bytes fit, six or ten do not.
        f.cpu.gdtr.base = 0xFFFFFF;
        assert_guest_fault(&mut f, 13);
    }
}

#[test]
fn iret_same_level_checks_all_six_bytes_before_looking_up_cs() {
    for (sp, limit, down) in [
        (0x0100, 0x0103, false),
        (0x0100, 0x0104, false),
        (0xFFFB, 0xFFFF, false),
        (0xFFFC, 0xFFFF, false),
        (0xFFFB, 0x7FFF, true),
        (0xFFFC, 0x7FFF, true),
    ] {
        let mut f = Fixture::new(0, 0, Table::Gdt);
        set_source_stack(&mut f, sp, limit, down);
        f.cpu.gdtr.base = 0xFFFFFF;
        assert_guest_fault(&mut f, 12);
    }
}

#[test]
fn iret_outer_checks_all_ten_bytes_before_looking_up_descriptors() {
    for (sp, limit, down) in [
        (0x0100, 0x0108, false),
        (0xFFF7, 0xFFFF, false),
        (0xFFFA, 0xFFFF, false),
        (0xFFFC, 0xFFFF, false),
        (0xFFF7, 0x7FFF, true),
        (0xFFFC, 0x7FFF, true),
    ] {
        let mut f = Fixture::new(0, 3, Table::Gdt);
        set_source_stack(&mut f, sp, limit, down);
        f.cpu.gdtr.base = 0xFFFFFF;
        assert_guest_fault(&mut f, 12);
    }
}

#[test]
fn iret_null_cs_includes_nonzero_rpl_and_does_not_fetch_a_descriptor() {
    for level in 0..=3 {
        let mut f = Fixture::new(level, level, Table::Gdt);
        f.set_frame_word(1, u16::from(level)); // Selectors 0000h..0003h are null.
        f.cpu.gdtr.base = 0xFFFFFF;
        assert_guest_fault(&mut f, 13);
    }
}

#[test]
fn iret_invalid_cs_type_privilege_or_presence_preserves_return_state() {
    for table in [Table::Gdt, Table::Ldt] {
        for (access, vector) in [
            (0xD2, 13), // Data, not code.
            (0xBA, 13), // Non-conforming DPL 1 does not match return CPL 2.
            (0xFE, 13), // Conforming DPL 3 exceeds return CPL 2.
            (0x5A, 11), // Valid DPL 2 code, but not present.
        ] {
            let mut f = Fixture::new(2, 2, table);
            f.set_code(access, 0xFFFF);
            assert_guest_fault(&mut f, vector);
        }
    }
}

#[test]
fn iret_outer_rejects_invalid_ss_type_privilege_or_presence() {
    for table in [Table::Gdt, Table::Ldt] {
        for null in 0..=3 {
            let mut f = Fixture::new(0, 3, table);
            f.set_frame_word(4, null);
            assert_guest_fault(&mut f, 13);
        }
        for rpl in 0..3 {
            let mut f = Fixture::new(0, 3, table);
            f.set_frame_word(4, (f.return_ss & 0xFFFC) | rpl);
            assert_guest_fault(&mut f, 13);
        }
        for (access, vector) in [
            (0x92, 13),
            (0xB2, 13),
            (0xD2, 13), // DPL must be 3.
            (0xF0, 13), // Read-only data.
            (0xFA, 13), // Code.
            (0xE2, 13), // System descriptor.
            (0x72, 12), // Correct privilege/type, but not present: #SS, not #NP.
        ] {
            let mut f = Fixture::new(0, 3, table);
            f.set_stack(access, 0xFFFF);
            assert_guest_fault(&mut f, vector);
        }
    }
}

#[test]
fn iret_descriptor_table_limits_cover_the_complete_cs_and_ss_entries() {
    for table in [Table::Gdt, Table::Ldt] {
        let mut f = Fixture::new(0, 3, table);
        f.set_table_limit((f.return_cs & 0xFFF8) + 6);
        assert_guest_fault(&mut f, 13);

        let mut f = Fixture::new(0, 3, table);
        f.set_table_limit((f.return_ss & 0xFFF8) + 6);
        assert_guest_fault(&mut f, 13);
    }
}

#[test]
fn iret_cs_presence_precedes_ss_and_ip_errors_and_ss_presence_precedes_ip_limit() {
    for table in [Table::Gdt, Table::Ldt] {
        let mut f = Fixture::new(0, 3, table);
        f.set_code(0x7A, RETURN_IP - 1);
        f.set_stack(0xF0, 0xFFFF);
        assert_guest_fault(&mut f, 11);

        let mut f = Fixture::new(0, 3, table);
        f.set_code(0xFA, RETURN_IP - 1);
        f.set_stack(0x72, 0xFFFF);
        assert_guest_fault(&mut f, 12);
    }
}

#[test]
fn iret_ip_limit_is_inclusive_and_out_of_range_faults_before_commit() {
    for table in [Table::Gdt, Table::Ldt] {
        for target in [0, 3] {
            let mut f = Fixture::new(0, target, table);
            let access = 0x9A | (target << 5);
            f.set_code(access, RETURN_IP);
            f.run();
            assert_eq!(f.cpu.ip, RETURN_IP);

            let mut f = Fixture::new(0, target, table);
            f.set_code(access, RETURN_IP - 1);
            assert_guest_fault(&mut f, 13);
        }
    }
}

#[test]
fn iret_truncated_frames_are_host_errors_without_partially_installing_state() {
    for target in [0, 3] {
        let frame_size = if target == 0 { 6 } else { 10 };
        for backed in 0..frame_size {
            let mut f = Fixture::new(0, target, Table::Gdt);
            f.memory
                .truncate(STACK_BASE as usize + usize::from(START_SP) + backed);
            assert_host_memory_error(&mut f);
        }
    }
}

#[test]
fn iret_valid_spans_ending_at_ffff_still_require_backing_for_the_last_byte() {
    for (target, sp) in [(0, 0xFFFA), (3, 0xFFF6)] {
        for down in [false, true] {
            let mut f = Fixture::new(0, target, Table::Gdt);
            set_source_stack(&mut f, sp, if down { 0x7FFF } else { 0xFFFF }, down);
            f.memory.truncate(STACK_BASE as usize + 0xFFFF);
            assert_host_memory_error(&mut f);
        }
    }
}
