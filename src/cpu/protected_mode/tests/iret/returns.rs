use super::*;

#[test]
fn iret_same_level_restores_state_and_sets_only_the_cs_accessed_bit() {
    for level in 0..=3 {
        for table in [Table::Gdt, Table::Ldt] {
            for kind in 0x18..=0x1B {
                let mut f = Fixture::new(level, level, table);
                let access = 0x80 | (level << 5) | kind;
                f.set_code(access, RETURN_IP); // The inclusive IP limit is legal.
                let before = Snapshot::new(&f.cpu);
                let memory = f.expected_accessed_memory(false);

                f.run();

                assert_loaded(&f.cpu.cs, f.return_cs, RETURN_CODE_BASE, RETURN_IP, access);
                assert_eq!(
                    (f.cpu.ip, f.cpu.sp, f.cpu.cpl, f.cpu.flags),
                    (RETURN_IP, START_SP + 6, level, 0x0CD7)
                );
                assert_eq!(segment_snapshot(&f.cpu.ss), before.segments[3]);
                assert_eq!(segment_snapshot(&f.cpu.ds), before.segments[1]);
                assert_eq!(segment_snapshot(&f.cpu.es), before.segments[2]);
                assert_unrelated_state_unchanged(&f.cpu, before);
                assert!(f.memory == memory, "only the selected CS A bit may change");
            }
        }
    }
}

#[test]
fn iret_same_level_reads_only_six_frame_bytes() {
    let mut f = Fixture::new(2, 2, Table::Gdt);
    f.set_stack(0x72, 0); // The unused outer-stack descriptor is not present.
    f.set_frame_word(3, 0xDEAD);
    f.set_frame_word(4, 0);
    f.memory
        .truncate(STACK_BASE as usize + usize::from(START_SP) + 6);
    let ss = segment_snapshot(&f.cpu.ss);
    let memory = f.expected_accessed_memory(false);

    f.run();

    assert_eq!(
        (f.cpu.ip, f.cpu.sp, f.cpu.cpl),
        (RETURN_IP, START_SP + 6, 2)
    );
    assert_eq!(segment_snapshot(&f.cpu.ss), ss);
    assert!(f.memory == memory);
}

#[test]
fn iret_same_level_frame_ending_at_ffff_wraps_sp_once() {
    for down in [false, true] {
        let mut f = Fixture::new(0, 0, Table::Gdt);
        if down {
            let cache = f.cpu.ss.cache.as_mut().unwrap();
            cache.access = 0x97;
            cache.limit = 0x7FFF;
        }
        f.set_frame(0xFFFA, 2);
        let memory = f.expected_accessed_memory(false);

        f.run();

        assert_eq!((f.cpu.ip, f.cpu.sp), (RETURN_IP, 0));
        assert!(f.memory == memory);
    }
}

#[test]
fn iret_outer_returns_restore_privilege_descriptors_and_the_new_stack() {
    for old in 0..3 {
        for target in old + 1..=3 {
            for table in [Table::Gdt, Table::Ldt] {
                for accessed in [0, 1] {
                    let mut f = Fixture::new(old, target, table);
                    let code_access = 0x9A | (target << 5) | accessed;
                    let stack_access = 0x92 | (target << 5) | accessed;
                    f.set_code(code_access, 0xFFFF);
                    f.set_stack(stack_access, 0xFFFF);
                    f.set_frame(START_SP, 0x3202);
                    f.memory[RETURN_CODE_BASE as usize + usize::from(RETURN_IP)] = 0x50; // PUSH AX.
                    let before = Snapshot::new(&f.cpu);
                    let memory = f.expected_accessed_memory(true);

                    f.run();

                    assert_loaded(
                        &f.cpu.cs,
                        f.return_cs,
                        RETURN_CODE_BASE,
                        0xFFFF,
                        code_access,
                    );
                    assert_loaded(
                        &f.cpu.ss,
                        f.return_ss,
                        RETURN_STACK_BASE,
                        0xFFFF,
                        stack_access,
                    );
                    assert_eq!(
                        (f.cpu.ip, f.cpu.sp, f.cpu.cpl),
                        (RETURN_IP, RETURN_SP, target)
                    );
                    assert_eq!(f.cpu.flags, if old == 0 { 0x3202 } else { 2 });
                    assert_eq!(segment_snapshot(&f.cpu.ds), (0, None));
                    assert_eq!(segment_snapshot(&f.cpu.es), (0, None));
                    assert_unrelated_state_unchanged(&f.cpu, before);
                    assert!(f.memory == memory);

                    // Fetch through the new CS and push through the new SS.
                    f.run();
                    assert_eq!((f.cpu.ip, f.cpu.sp), (RETURN_IP + 1, RETURN_SP - 2));
                    let address = RETURN_STACK_BASE as usize + usize::from(RETURN_SP - 2);
                    assert_eq!(
                        &f.memory[address..address + 2],
                        &before.general[0].to_le_bytes()
                    );
                    let frame = STACK_BASE as usize + usize::from(START_SP);
                    assert_eq!(&f.memory[frame..frame + 10], &memory[frame..frame + 10]);
                }
            }
        }
    }
}

#[test]
fn iret_conforming_returns_take_cpl_from_saved_cs_rpl_not_descriptor_dpl() {
    for (old, target) in [(3, 3), (0, 3), (1, 2)] {
        for dpl in 0..=target {
            for kind in 0x1C..=0x1F {
                for table in [Table::Gdt, Table::Ldt] {
                    let mut f = Fixture::new(old, target, table);
                    let access = 0x80 | (dpl << 5) | kind;
                    f.set_code(access, 0xFFFF);
                    let outer = old != target;
                    let ss = segment_snapshot(&f.cpu.ss);
                    let memory = f.expected_accessed_memory(outer);

                    f.run();

                    assert_loaded(&f.cpu.cs, f.return_cs, RETURN_CODE_BASE, 0xFFFF, access);
                    assert_eq!((f.cpu.ip, f.cpu.cpl), (RETURN_IP, target));
                    if outer {
                        assert_loaded(
                            &f.cpu.ss,
                            f.return_ss,
                            RETURN_STACK_BASE,
                            0xFFFF,
                            0x92 | (target << 5),
                        );
                        assert_eq!(f.cpu.sp, RETURN_SP);
                    } else {
                        assert_eq!(segment_snapshot(&f.cpu.ss), ss);
                        assert_eq!(f.cpu.sp, START_SP + 6);
                    }
                    assert!(f.memory == memory);
                }
            }
        }
    }
}

#[test]
fn iret_outer_restores_sp_zero_and_the_next_push_wraps_on_the_new_stack() {
    let mut f = Fixture::new(0, 3, Table::Gdt);
    f.set_frame_word(3, 0);
    f.memory[RETURN_CODE_BASE as usize + usize::from(RETURN_IP)] = 0x50;

    f.run();
    assert_eq!((f.cpu.sp, f.cpu.ss.value), (0, f.return_ss));
    f.run();
    assert_eq!(f.cpu.sp, 0xFFFE);
    let address = RETURN_STACK_BASE as usize + 0xFFFE;
    assert_eq!(&f.memory[address..address + 2], &0xA55Au16.to_le_bytes());
}

#[test]
fn iret_flags_use_old_cpl_iopl_and_restore_tf_and_saved_nt_independently() {
    for level in 0..=3u8 {
        let mut f = Fixture::new(level, level, Table::Gdt);
        for old_iopl in 0..=3u16 {
            for old_if in 0..=1u16 {
                for old_tf in 0..=1u16 {
                    let old_flags = 2 | (old_iopl << 12) | (old_if << 9) | (old_tf << 8);
                    for new_iopl in 0..=3u16 {
                        for new_if in 0..=1u16 {
                            for new_tf in 0..=1u16 {
                                for new_nt in 0..=1u16 {
                                    f.reset_instruction(old_flags); // Current NT remains zero.
                                    // Also set reserved bits 3, 5 and 15; clear fixed bit 1.
                                    let saved = 0x8CFD
                                        | (new_iopl << 12)
                                        | (new_if << 9)
                                        | (new_tf << 8)
                                        | (new_nt << 14);
                                    f.set_frame_word(2, saved);
                                    let iopl = if level == 0 { new_iopl } else { old_iopl };
                                    let if_bit = if u16::from(level) <= old_iopl {
                                        new_if
                                    } else {
                                        old_if
                                    };
                                    let expected = 0x0CD7
                                        | (iopl << 12)
                                        | (if_bit << 9)
                                        | (new_tf << 8)
                                        | (new_nt << 14);

                                    f.run();

                                    assert_eq!(
                                        f.cpu.flags, expected,
                                        "CPL={level}, old FLAGS={old_flags:04X}, saved FLAGS={saved:04X}"
                                    );
                                    assert_eq!(
                                        (f.cpu.ip, f.cpu.sp, f.cpu.cpl),
                                        (RETURN_IP, START_SP + 6, level)
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn iret_outer_flags_permissions_use_the_pre_return_privilege() {
    for (old, old_flags, saved, expected) in [
        (0, 0x0002, 0x3202, 0x3202),
        (1, 0x0002, 0x3202, 0x0002),
        (2, 0x2002, 0x3202, 0x2202),
        (2, 0x3202, 0x0002, 0x3002),
    ] {
        let mut f = Fixture::new(old, 3, Table::Gdt);
        f.cpu.flags = old_flags;
        f.set_frame_word(2, saved);

        f.run();

        assert_eq!((f.cpu.cpl, f.cpu.flags), (3, expected));
    }
}

#[test]
fn iret_outer_cleanup_covers_cached_data_and_readable_code_at_every_dpl() {
    for target in 1..=3 {
        for dpl in 0..=3 {
            for kind in [
                0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x1A, 0x1B, 0x1E, 0x1F,
            ] {
                let mut f = Fixture::new(0, target, Table::Gdt);
                let conforming = matches!(kind, 0x1E | 0x1F);
                let rpl = if conforming { 3 } else { u16::from(dpl) };
                let access = 0x80 | (dpl << 5) | kind;
                f.cpu.ds = segment(DATA_SELECTOR | rpl, 0x30000, 0x1234, access);
                f.cpu.es = segment(EXTRA_SELECTOR | rpl, 0x35000, 0x4321, access);
                let ds = segment_snapshot(&f.cpu.ds);
                let es = segment_snapshot(&f.cpu.es);
                let memory = f.expected_accessed_memory(true);

                f.run();

                let retain = conforming || dpl >= target;
                assert_eq!(
                    segment_snapshot(&f.cpu.ds),
                    if retain { ds } else { (0, None) }
                );
                assert_eq!(
                    segment_snapshot(&f.cpu.es),
                    if retain { es } else { (0, None) }
                );
                assert!(
                    f.memory == memory,
                    "cleanup must not write DS/ES descriptors"
                );
            }
        }
    }
}

#[test]
fn iret_outer_cleanup_checks_ds_and_es_independently() {
    for ds_conforming in [false, true] {
        let mut f = Fixture::new(0, 3, Table::Gdt);
        f.cpu.ds = segment(
            DATA_SELECTOR,
            0x30000,
            0x1234,
            if ds_conforming { 0x9E } else { 0x9A },
        );
        f.cpu.es = segment(
            EXTRA_SELECTOR,
            0x35000,
            0x4321,
            if ds_conforming { 0x9A } else { 0x9E },
        );
        let ds = segment_snapshot(&f.cpu.ds);
        let es = segment_snapshot(&f.cpu.es);

        f.run();

        assert_eq!(
            segment_snapshot(&f.cpu.ds),
            if ds_conforming { ds } else { (0, None) }
        );
        assert_eq!(
            segment_snapshot(&f.cpu.es),
            if ds_conforming { (0, None) } else { es }
        );
    }
}

#[test]
fn iret_outer_cleanup_uses_caches_even_after_descriptor_table_entries_change() {
    // IRET cleanup uses cached access rights, not a new segment load. See
    // Intel SDM Vol. 2A, PDF page 581, printed 3-479 (legacy protected IRET):
    // https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf#page=581
    for retain in [false, true] {
        let mut f = Fixture::new(0, 3, Table::Gdt);
        let (cached_access, table_access, rpl) = if retain {
            (0xF2, 0x93, 3)
        } else {
            (0x92, 0xF3, 0)
        };
        f.cpu.ds = segment(DATA_SELECTOR | rpl, 0x30000, 0x1234, cached_access);
        f.cpu.es = segment(EXTRA_SELECTOR | rpl, 0x35000, 0x4321, cached_access);
        write_descriptor(
            &mut f.memory,
            GDT_BASE as usize + usize::from(DATA_SELECTOR),
            0x25000,
            0,
            table_access,
        );
        write_descriptor(
            &mut f.memory,
            GDT_BASE as usize + usize::from(EXTRA_SELECTOR),
            0x26000,
            0,
            0,
        );
        let ds = segment_snapshot(&f.cpu.ds);
        let es = segment_snapshot(&f.cpu.es);
        let memory = f.expected_accessed_memory(true);

        f.run();

        assert_eq!(
            segment_snapshot(&f.cpu.ds),
            if retain { ds } else { (0, None) }
        );
        assert_eq!(
            segment_snapshot(&f.cpu.es),
            if retain { es } else { (0, None) }
        );
        assert!(f.memory == memory);
        // Subsequent memory references use the retained caches or raise #GP(0).
        let code = RETURN_CODE_BASE as usize + usize::from(RETURN_IP);
        if retain {
            f.memory[0x30002..0x30004].copy_from_slice(&0xBCDEu16.to_le_bytes());
            f.memory[0x35002..0x35004].copy_from_slice(&0x1234u16.to_le_bytes());
            f.memory[code..code + 7].copy_from_slice(&[0xA1, 2, 0, 0x26, 0xA1, 2, 0]);
            f.run();
            assert_eq!(f.cpu.ax, 0xBCDE);
            f.run();
            assert_eq!(f.cpu.ax, 0x1234);
        } else {
            f.memory[code..code + 3].copy_from_slice(&[0xA1, 0, 0]);
            assert_guest_fault(&mut f, 13);
            f.memory[code..code + 4].copy_from_slice(&[0x26, 0xA1, 0, 0]);
            assert_guest_fault(&mut f, 13);
        }
    }
}
