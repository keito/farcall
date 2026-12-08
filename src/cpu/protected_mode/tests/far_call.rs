use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{Cpu, CpuError, CpuModel, CpuStepResult, SegmentState};
use crate::memory::MemoryError;
use crate::registers::SegmentReg;

use super::SegmentDescriptor;

// Calls directly to code descriptors, through both 9A and FF /3. No call
// gates, task switches, RETF, or IDT delivery are exercised here.
// Intel 80286/80287 PRM (1987), PDF page 232, printed B-24:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=232
// Order: pointer access, selector/type/privilege, presence, stack space, IP.
// Fault checks observe vectors and restart state; the current step event
// does not carry the selector error code.

#[derive(Clone, Copy, Debug)]
enum Encoding {
    Immediate,
    Indirect,
}

const ENCODINGS: [Encoding; 2] = [Encoding::Immediate, Encoding::Indirect];

impl Encoding {
    fn instruction(self, selector: u16, offset: u16) -> Vec<u8> {
        // Last segment prefix wins for FF /3's pointer source; neither
        // prefix may redirect the return-address writes away from SS.
        let mut bytes = vec![0x26, 0x3E];
        match self {
            Self::Immediate => {
                bytes.push(0x9A);
                bytes.extend_from_slice(&offset.to_le_bytes());
                bytes.extend_from_slice(&selector.to_le_bytes());
            }
            Self::Indirect => bytes.extend_from_slice(&[0xFF, 0x1E, 0x01, 0x02]),
        }
        bytes
    }
}

struct Fixture {
    cpu: Cpu,
    memory: Vec<u8>,
    encoding: Encoding,
    selector: u16,
    offset: u16,
    access: u8,
    return_ip: u16,
}

impl Fixture {
    fn new(encoding: Encoding, cpl: u8, selector: u16, offset: u16, access: u8, ip: u16) -> Self {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        [
            cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
        ] = [
            0xA55A, 0x1234, 0x2345, 0x3456, 0x0800, 0x4567, 0x5678, 0x6789,
        ];
        for (reg, selector, base, access) in [
            (SegmentReg::Cs, 0x0010, 0x10000, 0x9B),
            (SegmentReg::Ds, 0x0018, 0x20000, 0x93),
            (SegmentReg::Es, 0x0020, 0x30000, 0x93),
            (SegmentReg::Ss, 0x0028, 0x40000, 0x93),
        ] {
            cpu.set_segment_state(
                reg,
                SegmentState::from_descriptor(
                    selector | u16::from(cpl),
                    SegmentDescriptor {
                        base,
                        limit: 0xFFFF,
                        access: access | (cpl << 5),
                    },
                ),
            );
        }
        cpu.ip = ip;
        cpu.flags = 0x0FD7;
        cpu.msw = 0xFFF1;
        cpu.cpl = cpl;
        cpu.gdtr.base = 0x50000;
        cpu.gdtr.limit = 0x003F;
        let mut memory = vec![0xCC; 0x60000];
        // Destination entry 1: base 30003h, limit 1234h. Source CS, SS and
        // DS all have different bases, making real-mode translation visible.
        memory[0x50008..0x50010].copy_from_slice(&[0x34, 0x12, 0x03, 0, 0x03, access, 0, 0]);
        memory[0x20201..0x20203].copy_from_slice(&offset.to_le_bytes());
        memory[0x20203..0x20205].copy_from_slice(&selector.to_le_bytes());
        memory[0x30003 + usize::from(offset)] = 0x90; // NOP at destination.
        let instruction = encoding.instruction(selector, offset);
        let start = 0x10000 + usize::from(ip);
        memory[start..start + instruction.len()].copy_from_slice(&instruction);
        let return_ip = ip.wrapping_add(instruction.len() as u16);
        Self {
            cpu,
            memory,
            encoding,
            selector,
            offset,
            access,
            return_ip,
        }
    }

    fn assert_success(&mut self) {
        let mut expected = CpuSnapshot::new(&self.cpu);
        let new_sp = self.cpu.sp.wrapping_sub(4);
        expected.general[4] = new_sp;
        expected.ip = self.offset;
        expected.segments[0] = (
            (self.selector & 0xFFFC) | u16::from(self.cpu.cpl),
            Some((0x30003, 0x1234, self.access)),
        );
        let mut expected_memory = self.memory.clone();
        // Return IP is on top, with the original CS in the next word.
        let stack = 0x40000 + usize::from(new_sp);
        expected_memory[stack..stack + 2].copy_from_slice(&self.return_ip.to_le_bytes());
        expected_memory[stack + 2..stack + 4]
            .copy_from_slice(&self.cpu.segment_reg(SegmentReg::Cs).to_le_bytes());
        expected_memory[0x5000D] = self.access | 1;

        assert!(
            matches!(
                self.cpu.step(self.memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ),
            "{:?}: expected successful protected-mode CALL",
            self.encoding
        );
        self.assert_loaded_state(expected);
        assert!(
            self.memory == expected_memory,
            "{:?}: only the return address and descriptor accessed bit may change",
            self.encoding
        );

        // Verify instruction fetch uses the installed descriptor base. A NOP
        // also permits testing a target exactly at the inclusive CS limit.
        assert!(matches!(
            self.cpu.step(self.memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        expected.ip = self.offset.wrapping_add(1);
        self.assert_loaded_state(expected);
        assert!(self.memory == expected_memory);
    }

    fn assert_loaded_state(&self, mut expected: CpuSnapshot) {
        let mut actual = CpuSnapshot::new(&self.cpu);
        // The A-bit's architectural assertion is in descriptor memory;
        // tolerate either cached representation while checking all other bits.
        for state in [&mut actual, &mut expected] {
            if let Some((_, _, access)) = &mut state.segments[0].1 {
                *access &= !1;
            }
        }
        assert_eq!(
            actual, expected,
            "{:?}: selector={:04X}, access={:02X}",
            self.encoding, self.selector, self.access
        );
    }

    fn assert_fault(&mut self, vector: u8) {
        let before = CpuSnapshot::new(&self.cpu);
        let original_memory = self.memory.clone();
        let result = self
            .cpu
            .step(self.memory.as_mut_slice())
            .expect("a rejected protected-mode CALL must report a guest fault");
        assert!(
            matches!(result, CpuStepResult::Fault { fault, restart_ip, .. }
            if fault.vector() == vector && restart_ip == before.ip),
            "{:?}: selector={:04X}, access={:02X}, offset={:04X}: expected vector {vector} at the first prefix",
            self.encoding,
            self.selector,
            self.access,
            self.offset
        );
        assert_eq!(
            CpuSnapshot::new(&self.cpu),
            before,
            "{:?}: a rejected CALL must preserve registers and caches",
            self.encoding
        );
        assert!(
            self.memory == original_memory,
            "{:?}: a rejected CALL must not write a partial return address or accessed bit",
            self.encoding
        );
    }
}

#[test]
fn protected_far_call_nonconforming_code_installs_cache_and_saves_return_address() {
    for encoding in ENCODINGS {
        for cpl in [0u8, 3] {
            for rpl in 0..=u16::from(cpl) {
                for offset in [0x0020, 0x1234] {
                    Fixture::new(
                        encoding,
                        cpl,
                        0x0008 | rpl,
                        offset,
                        0x9B | (cpl << 5),
                        0x0100,
                    )
                    .assert_success();
                }
            }
        }
    }
}

#[test]
fn protected_far_call_conforming_code_preserves_cpl_and_stamps_cs_rpl() {
    for encoding in ENCODINGS {
        for (cpl, dpl) in [(0u8, 0u8), (3, 0), (3, 3)] {
            for kind in [0x9D, 0x9F] {
                // Execute-only and readable conforming code.
                for rpl in 0..=3 {
                    Fixture::new(
                        encoding,
                        cpl,
                        0x0008 | rpl,
                        0x0020,
                        kind | (dpl << 5),
                        0x0100,
                    )
                    .assert_success();
                }
            }
        }
    }
}

#[test]
fn protected_far_call_sets_the_destination_accessed_bit() {
    for encoding in ENCODINGS {
        Fixture::new(encoding, 0, 0x0008, 0x0020, 0x9A, 0x0100).assert_success();
    }
}

#[test]
fn protected_far_call_rejects_null_type_table_and_privilege_errors_without_writes() {
    for encoding in ENCODINGS {
        for selector in 0..=3 {
            Fixture::new(encoding, 0, selector, 0x0020, 0x9B, 0x0100).assert_fault(13);
        }
        for (cpl, selector, access) in [
            (0, 0x0008, 0x93), // Data, not code.
            (0, 0x0008, 0x13), // Invalid type wins even when not present.
            (0, 0x0008, 0x82), // LDT system descriptor, not a callable target.
            (0, 0x0040, 0x9B), // Index is outside the GDT.
            (0, 0x000B, 0x9B), // Nonconforming RPL exceeds CPL.
            (0, 0x0008, 0xFB), // Nonconforming DPL exceeds CPL.
            (3, 0x000B, 0x9B), // Nonconforming DPL is below CPL.
            (0, 0x0008, 0xFF), // Conforming DPL exceeds CPL.
            (3, 0x000B, 0x1B), // Privilege failure precedes not-present.
        ] {
            Fixture::new(encoding, cpl, selector, 0x0020, access, 0x0100).assert_fault(13);
        }
    }
}

#[test]
fn protected_far_call_not_present_precedes_stack_space_and_target_offset_checks() {
    for encoding in ENCODINGS {
        for offset in [0x0020, 0x1235] {
            for short_stack in [false, true] {
                let mut f = Fixture::new(encoding, 0, 0x0008, offset, 0x1B, 0x0100);
                if short_stack {
                    let cache = f.cpu.ss.cache.as_mut().unwrap();
                    cache.access = 0x97;
                    cache.limit = 0x07FD; // First pushed word fits; second does not.
                }
                f.assert_fault(11);
            }
        }
    }
}

#[test]
fn protected_far_call_out_of_limit_ip_faults_before_stack_or_cs_changes() {
    for encoding in ENCODINGS {
        Fixture::new(encoding, 0, 0x0008, 0x1235, 0x9B, 0x0100).assert_fault(13);
    }
}

#[test]
fn protected_far_call_checks_the_complete_stack_frame_before_ip_and_any_push() {
    for encoding in ENCODINGS {
        for offset in [0x0020, 0x1235] {
            for (sp, limit, access) in [
                (0x0800, 0x07FD, 0x97), // Expand-down: CS fits, return IP does not.
                (0x0800, 0x07FC, 0x97), // New SP equals the excluded lower limit.
                (0x0800, 0x07FE, 0x93), // Upper limit excludes the last saved byte.
                (0x0001, 0xFFFF, 0x93), // A pushed word would cross FFFF.
            ] {
                let mut f = Fixture::new(encoding, 0, 0x0008, offset, 0x9B, 0x0100);
                f.cpu.sp = sp;
                let cache = f.cpu.ss.cache.as_mut().unwrap();
                cache.limit = limit;
                cache.access = access;
                f.assert_fault(12);
            }
        }
    }
}

#[test]
fn protected_far_call_saves_ip_after_prefixes_and_operands_including_ip_wrap() {
    for encoding in ENCODINGS {
        let len = encoding.instruction(0x0008, 0x0020).len();
        let boundary_ip = (0x10000 - len) as u16;
        for ip in [0x0100, boundary_ip] {
            let mut f = Fixture::new(encoding, 0, 0x0008, 0x0020, 0x9B, ip);
            f.cpu.sp = 0x0801; // Unaligned stack words are valid.
            f.assert_success();
        }
    }
}

#[test]
fn protected_far_call_indirect_requires_the_complete_pointer_before_pushing() {
    for limit in [0x0201, 0x0202, 0x0203] {
        let mut f = Fixture::new(Encoding::Indirect, 0, 0x0008, 0x0020, 0x9B, 0x0100);
        f.cpu.ds.cache.as_mut().unwrap().limit = limit;
        f.assert_fault(13);
    }
}

#[test]
fn protected_far_call_indirect_truncated_pointer_is_a_host_error_without_stack_changes() {
    for available in 0..4 {
        let mut f = Fixture::new(Encoding::Indirect, 0, 0x0008, 0x0020, 0x9B, 0x0100);
        f.memory.truncate(0x20201 + available);
        let mut expected = CpuSnapshot::new(&f.cpu);
        expected.ip = f.return_ip; // Host errors propagate after decoding.
        let original_memory = f.memory.clone();
        assert!(
            matches!(
                f.cpu.step(f.memory.as_mut_slice()),
                Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
            ),
            "available={available}: incomplete pointer must report a host memory error"
        );
        assert_eq!(CpuSnapshot::new(&f.cpu), expected);
        assert!(
            f.memory == original_memory,
            "incomplete pointer must not change memory"
        );
    }
}
