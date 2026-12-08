use super::{
    Cpu, CpuError, CpuModel, CpuSnapshot, CpuStepResult, Encoding, MemoryError, SegmentDescriptor,
    SegmentReg, SegmentState,
};
use crate::cpu::tests::support::{SegmentSnapshot, segment_snapshot};

// Outer RETF frames contain IP, CS, N parameter bytes, saved SP, saved SS.
// Source-frame size is 8+N; restored SP is saved SP+N modulo 65536.
// Intel 80286/80287 PRM (1987), PDF pages 147 (7-21) and 303 (B-95):
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=147
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=303

const START_IP: u16 = 0x0100;
const START_SP: u16 = 0x0800;
const RETURN_IP: u16 = 0x1234;
const SAVED_SP: u16 = 0x7FFE;
const STACK_BASE: usize = 0x40000;
const RETURN_CODE_BASE: u32 = 0x30003;
const RETURN_STACK_BASE: u32 = 0x60000;
// Keep tables below the source stack so truncating a frame still permits
// descriptor lookup; the bounds error must come from the missing frame bytes.
const GDT_BASE: u32 = 0x20003;
const LDT_BASE: u32 = 0x25005;
const ENCODINGS: [Encoding; 5] = [
    Encoding::Plain,
    Encoding::Immediate(0),
    Encoding::Immediate(3),
    Encoding::Immediate(6),
    Encoding::Immediate(0x0101),
];

#[derive(Clone, Copy, Debug)]
enum Table {
    Gdt,
    Ldt,
}

struct Fixture {
    cpu: Cpu,
    memory: Vec<u8>,
    encoding: Encoding,
    table: Table,
    return_level: u8,
    return_cs: u16,
    return_ss: u16,
    cs_entry: usize,
    ss_entry: usize,
    saved_sp: u16,
}

fn segment(value: u16, base: u32, limit: u16, access: u8) -> SegmentState {
    SegmentState::from_descriptor(
        value,
        SegmentDescriptor {
            base,
            limit,
            access,
        },
    )
}

fn write_descriptor(memory: &mut [u8], address: usize, base: u32, limit: u16, access: u8) {
    let base = base.to_le_bytes();
    let limit = limit.to_le_bytes();
    memory[address..address + 8]
        .copy_from_slice(&[limit[0], limit[1], base[0], base[1], base[2], access, 0, 0]);
}

impl Fixture {
    fn new(old_level: u8, return_level: u8, table: Table, encoding: Encoding, sp: u16) -> Self {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        [
            cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
        ] = [0xA55A, 0x1234, 0x2345, 0x3456, sp, 0x4567, 0x5678, 0x6789];
        for (reg, value, base, access) in [
            (SegmentReg::Cs, 0x0010, 0x10000, 0x9B),
            (SegmentReg::Ds, 0x0018, 0x20000, 0x93),
            (SegmentReg::Es, 0x0020, 0x25000, 0x93),
            (SegmentReg::Ss, 0x0028, STACK_BASE as u32, 0x93),
        ] {
            cpu.set_segment_state(
                reg,
                segment(
                    value | u16::from(old_level),
                    base,
                    0xFFFF,
                    access | (old_level << 5),
                ),
            );
        }
        cpu.ip = START_IP;
        cpu.flags = 0x4FD7; // RETF preserves FLAGS, including NT.
        cpu.msw = 0xFFF1;
        cpu.cpl = old_level;
        cpu.gdtr.base = GDT_BASE;
        cpu.gdtr.limit = 0x003F;
        cpu.ldtr = segment(0x0038, LDT_BASE, 0x000F, 0x82);
        let mut memory = vec![0xCC; 0x70000];
        let instruction = encoding.instruction();
        memory[0x10100..0x10100 + instruction.len()].copy_from_slice(&instruction);
        let (cs, ss, cs_entry, ss_entry) = match table {
            Table::Gdt => (
                0x0008,
                0x0030,
                GDT_BASE as usize + 8,
                GDT_BASE as usize + 0x30,
            ),
            Table::Ldt => (0x0004, 0x000C, LDT_BASE as usize, LDT_BASE as usize + 8),
        };
        let mut f = Self {
            cpu,
            memory,
            encoding,
            table,
            return_level,
            return_cs: cs | u16::from(return_level),
            return_ss: ss | u16::from(return_level),
            cs_entry,
            ss_entry,
            saved_sp: SAVED_SP,
        };
        f.set_code(0x9A | (return_level << 5), 0xFFFF);
        f.set_stack(0x92 | (return_level << 5), 0xFFFF);
        f.set_frame_word(0, RETURN_IP);
        f.set_frame_word(2, f.return_cs);
        f.set_saved_sp(SAVED_SP);
        f.set_frame_word(6 + usize::from(encoding.cleanup_bytes()), f.return_ss);
        // NOP tests the new CS; PUSH AX tests the restored SS and adjusted SP.
        let target = RETURN_CODE_BASE as usize + usize::from(RETURN_IP);
        f.memory[target..target + 2].copy_from_slice(&[0x90, 0x50]);
        f
    }

    fn set_frame_word(&mut self, byte_offset: usize, value: u16) {
        // Do not wrap fixture writes: invalid logical frames must be rejected
        // even when host RAM happens to back the adjacent physical addresses.
        let address = STACK_BASE + usize::from(self.cpu.sp) + byte_offset;
        self.memory[address..address + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn set_saved_sp(&mut self, value: u16) {
        self.saved_sp = value;
        self.set_frame_word(4 + usize::from(self.encoding.cleanup_bytes()), value);
    }

    fn set_code(&mut self, access: u8, limit: u16) {
        write_descriptor(
            &mut self.memory,
            self.cs_entry,
            RETURN_CODE_BASE,
            limit,
            access,
        );
    }

    fn set_stack(&mut self, access: u8, limit: u16) {
        write_descriptor(
            &mut self.memory,
            self.ss_entry,
            RETURN_STACK_BASE,
            limit,
            access,
        );
    }

    fn set_table_limit(&mut self, limit: u16) {
        match self.table {
            Table::Gdt => self.cpu.gdtr.limit = limit,
            Table::Ldt => self.cpu.ldtr.cache.as_mut().unwrap().limit = limit,
        }
    }

    fn expected_state(
        &self,
        code_access: u8,
        stack_access: u8,
        stack_limit: u16,
        data: [SegmentSnapshot; 2],
    ) -> CpuSnapshot {
        let mut expected = CpuSnapshot::new(&self.cpu);
        expected.ip = RETURN_IP;
        expected.general[4] =
            (u32::from(self.saved_sp) + u32::from(self.encoding.cleanup_bytes())) as u16;
        expected.cpl = self.return_level;
        expected.segments[0] = (
            self.return_cs,
            Some((RETURN_CODE_BASE, 0xFFFF, code_access)),
        );
        expected.segments[1..3].copy_from_slice(&data);
        expected.segments[3] = (
            self.return_ss,
            Some((RETURN_STACK_BASE, stack_limit, stack_access)),
        );
        expected
    }

    fn expected_memory(&self) -> Vec<u8> {
        let mut expected = self.memory.clone();
        expected[self.cs_entry + 5] |= 1;
        expected[self.ss_entry + 5] |= 1;
        expected
    }

    fn run(&mut self) {
        assert!(
            matches!(
                self.cpu.step(self.memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ),
            "{:?}, {:?}: expected successful RETF or destination instruction",
            self.encoding,
            self.table
        );
    }

    fn assert_state(&self, mut expected: CpuSnapshot) {
        let mut actual = CpuSnapshot::new(&self.cpu);
        // The architectural A bits are checked in table memory. Allow either
        // cached representation while preserving every other descriptor bit.
        for state in [&mut actual, &mut expected] {
            for index in [0, 3] {
                if let Some((_, _, access)) = &mut state.segments[index].1 {
                    *access &= !1;
                }
            }
        }
        assert_eq!(
            actual, expected,
            "{:?}, {:?}, return CPL={}",
            self.encoding, self.table, self.return_level
        );
    }

    fn assert_success(&mut self, code_access: u8, stack_access: u8, data: [SegmentSnapshot; 2]) {
        let mut expected = self.expected_state(code_access, stack_access, 0xFFFF, data);
        let mut expected_memory = self.expected_memory();
        self.run();
        self.assert_state(expected);
        assert!(
            self.memory == expected_memory,
            "only the return CS/SS accessed bits may change"
        );
        self.run(); // NOP through the restored CS cache.
        expected.ip += 1;
        self.assert_state(expected);
        assert!(self.memory == expected_memory);
        self.run(); // PUSH AX through the restored SS cache.
        expected.ip += 1;
        expected.general[4] = expected.general[4].wrapping_sub(2);
        let destination = RETURN_STACK_BASE as usize + usize::from(expected.general[4]);
        expected_memory[destination..destination + 2]
            .copy_from_slice(&expected.general[0].to_le_bytes());
        self.assert_state(expected);
        assert!(
            self.memory == expected_memory,
            "PUSH must use the new SS and cleanup-adjusted SP"
        );
    }

    fn assert_fault(&mut self, vector: u8) {
        let before = CpuSnapshot::new(&self.cpu);
        let memory = self.memory.clone();
        let result = self
            .cpu
            .step(self.memory.as_mut_slice())
            .expect("guest faults must not become host errors");
        assert!(
            matches!(result, CpuStepResult::Fault { fault, restart_ip, .. }
            if fault.vector() == vector && restart_ip == before.ip),
            "{:?}, {:?}: expected vector {vector} at the first prefix",
            self.encoding,
            self.table
        );
        assert_eq!(
            CpuSnapshot::new(&self.cpu),
            before,
            "a rejected return must preserve CPU state"
        );
        assert!(
            self.memory == memory,
            "a rejected return must not change the frame or accessed bits"
        );
    }
}

#[test]
fn outer_retf_restores_all_outward_levels_tables_frames_and_accessed_bits() {
    for old in 0..3 {
        for target in old + 1..=3 {
            for table in [Table::Gdt, Table::Ldt] {
                for encoding in ENCODINGS {
                    for accessed in [0, 1] {
                        let mut f = Fixture::new(old, target, table, encoding, START_SP);
                        let code = 0x9A | (target << 5) | accessed;
                        let stack = 0x92 | (target << 5) | accessed;
                        f.set_code(code, 0xFFFF);
                        f.set_stack(stack, 0xFFFF);
                        // Old-level data becomes inaccessible; conforming code
                        // remains accessible. Check the two registers separately.
                        f.cpu.es = segment(0x0020, 0x25000, 0xFFFF, 0x9E);
                        let es = segment_snapshot(&f.cpu.es);
                        f.assert_success(code, stack, [(0, None), es]);
                    }
                }
            }
        }
    }
}

#[test]
fn outer_retf_conforming_code_preserves_return_cpl_and_wraps_restored_sp() {
    for table in [Table::Gdt, Table::Ldt] {
        for code in [0x9C, 0x9E] {
            let mut f = Fixture::new(0, 3, table, Encoding::Immediate(6), START_SP);
            f.set_code(code, 0xFFFF);
            f.set_saved_sp(0xFFFE);
            f.assert_success(code, 0xF2, [(0, None); 2]);
            // Saved FFFE plus six becomes 0004; the following PUSH uses 0002.
            assert_eq!(f.cpu.sp, 0x0002);
            assert_eq!(f.cpu.cpl, 3, "conforming DPL 0 must not become the new CPL");
        }
    }
}

#[test]
fn outer_retf_full_frame_may_end_at_ffff_but_oversized_cleanup_faults_before_lookup() {
    for table in [Table::Gdt, Table::Ldt] {
        for encoding in ENCODINGS {
            let sp = (0x10000u32 - 8 - u32::from(encoding.cleanup_bytes())) as u16;
            for expand_down in [false, true] {
                let mut f = Fixture::new(0, 3, table, encoding, sp);
                if expand_down {
                    let cache = f.cpu.ss.cache.as_mut().unwrap();
                    cache.access = 0x97;
                    cache.limit = 0x7FFF;
                }
                f.assert_success(0xFA, 0xF2, [(0, None); 2]);
            }
        }
    }
    for cleanup in [0xFFF9, 0xFFFF] {
        let mut f = Fixture::new(0, 3, Table::Gdt, Encoding::Immediate(cleanup), START_SP);
        // Any descriptor fetch would be an unbacked host access. The full
        // frame must first fail with #SS, without wrapping its byte count.
        f.cpu.gdtr.base = 0x80000;
        f.assert_fault(12);
    }
}

#[test]
fn outer_retf_fault_order_preserves_cpu_memory_and_both_descriptor_accessed_bits() {
    for table in [Table::Gdt, Table::Ldt] {
        for encoding in ENCODINGS {
            let mut f = Fixture::new(0, 3, table, encoding, START_SP);
            f.cpu.ss.cache.as_mut().unwrap().limit = START_SP + encoding.cleanup_bytes() + 6;
            f.set_code(0x7A, 0xFFFF);
            f.assert_fault(12); // Missing final frame byte precedes CS presence.

            for (code, vector) in [(0xF2, 13), (0x9A, 13), (0x7A, 11)] {
                let mut f = Fixture::new(0, 3, table, encoding, START_SP);
                f.set_code(code, 0xFFFF);
                f.assert_fault(vector);
            }
            for (stack, vector) in [(0x92, 13), (0xF0, 13), (0xFA, 13), (0xE2, 13), (0x72, 12)] {
                let mut f = Fixture::new(0, 3, table, encoding, START_SP);
                f.set_stack(stack, 0xFFFF);
                f.assert_fault(vector);
            }
            for selector in 0..=3 {
                let mut f = Fixture::new(0, 3, table, encoding, START_SP);
                f.set_frame_word(6 + usize::from(encoding.cleanup_bytes()), selector);
                f.assert_fault(13); // Null outer SS, regardless of RPL.
            }
            for rpl in 0..3 {
                let mut f = Fixture::new(0, 3, table, encoding, START_SP);
                f.set_frame_word(
                    6 + usize::from(encoding.cleanup_bytes()),
                    (f.return_ss & 0xFFFC) | rpl,
                );
                f.assert_fault(13);
            }
            for ss_limit in [false, true] {
                let mut f = Fixture::new(0, 3, table, encoding, START_SP);
                let selector = if ss_limit { f.return_ss } else { f.return_cs };
                f.set_table_limit((selector & 0xFFF8) + 6);
                f.assert_fault(13);
            }
            let mut f = Fixture::new(0, 3, table, encoding, START_SP);
            f.set_code(0x7A, RETURN_IP - 1);
            f.set_stack(0xF0, 0xFFFF);
            f.assert_fault(11); // CS presence precedes SS type and IP limit.
            let mut f = Fixture::new(0, 3, table, encoding, START_SP);
            f.set_code(0xFA, RETURN_IP - 1);
            f.set_stack(0x72, 0xFFFF);
            f.assert_fault(12); // SS presence precedes IP limit.
            let mut f = Fixture::new(0, 3, table, encoding, START_SP);
            f.set_code(0xFA, RETURN_IP - 1);
            f.assert_fault(13);
        }
    }
}

#[test]
fn outer_retf_truncated_frames_are_host_errors_without_partial_state_changes() {
    for encoding in ENCODINGS {
        for available in 0..8 + usize::from(encoding.cleanup_bytes()) {
            let mut f = Fixture::new(0, 3, Table::Gdt, encoding, START_SP);
            f.memory
                .truncate(STACK_BASE + usize::from(START_SP) + available);
            let mut expected = CpuSnapshot::new(&f.cpu);
            // Host errors propagate with the instruction fully decoded.
            expected.ip = START_IP + encoding.instruction().len() as u16;
            let memory = f.memory.clone();
            assert!(
                matches!(
                    f.cpu.step(f.memory.as_mut_slice()),
                    Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
                ),
                "{:?}, available={available}: expected host bounds error",
                encoding
            );
            assert_eq!(
                CpuSnapshot::new(&f.cpu),
                expected,
                "{:?}, available={available}",
                encoding
            );
            assert!(
                f.memory == memory,
                "truncated frames must not change accessed bits or stack bytes"
            );
        }
    }
}

#[test]
fn outer_retf_defers_restored_sp_validation_and_cleans_ds_es_using_cached_rights() {
    for table in [Table::Gdt, Table::Ldt] {
        for encoding in ENCODINGS {
            for retain in [false, true] {
                let mut f = Fixture::new(0, 3, table, encoding, START_SP);
                f.set_stack(0xF2, 0); // Restored SP is outside this segment.
                let (access, rpl, table_access) = if retain {
                    (0xF2, 3, 0x93)
                } else {
                    (0x92, 0, 0xF3)
                };
                f.cpu.ds = segment(0x0018 | rpl, 0x20000, 0xFFFF, access);
                f.cpu.es = segment(0x0020 | rpl, 0x25000, 0xFFFF, access);
                // Contradict the loaded caches in the GDT. Return cleanup
                // must use cached rights, without reloading or touching A bits.
                write_descriptor(
                    &mut f.memory,
                    GDT_BASE as usize + 0x18,
                    0x21000,
                    0,
                    table_access,
                );
                write_descriptor(
                    &mut f.memory,
                    GDT_BASE as usize + 0x20,
                    0x26000,
                    0,
                    table_access,
                );
                let data = if retain {
                    [segment_snapshot(&f.cpu.ds), segment_snapshot(&f.cpu.es)]
                } else {
                    [(0, None); 2]
                };
                let mut expected = f.expected_state(0xFA, 0xF2, 0, data);
                let memory = f.expected_memory();
                f.run();
                f.assert_state(expected);
                assert!(f.memory == memory);
                // No new-stack access is needed to fetch from the new CS.
                f.run();
                expected.ip += 1;
                f.assert_state(expected);
                assert!(f.memory == memory);
            }
        }
    }
}
