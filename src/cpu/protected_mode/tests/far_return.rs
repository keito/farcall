use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{Cpu, CpuError, CpuModel, CpuStepResult, SegmentState};
use crate::memory::MemoryError;
use crate::registers::SegmentReg;

use super::SegmentDescriptor;

mod outer;

// RETF: Intel 80286/80287 PRM (1987), PDF pages 302-303,
// printed B-94/B-95. Validate the frame and return target before committing
// CS:IP or SP. RETF leaves FLAGS unchanged, including NT.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=302
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=303
// Same-level cases are below; outer-level cases are in the outer module.
// IDT delivery is outside these scenarios. Fault assertions use step's
// vector/restart contract, which currently omits error codes.

#[derive(Clone, Copy, Debug)]
enum Encoding {
    Plain,
    Immediate(u16),
}

const ENCODINGS: [Encoding; 4] = [
    Encoding::Plain,
    Encoding::Immediate(0),
    Encoding::Immediate(2),
    Encoding::Immediate(0xFFFF),
];

impl Encoding {
    fn cleanup_bytes(self) -> u16 {
        match self {
            Self::Plain => 0,
            Self::Immediate(bytes) => bytes,
        }
    }

    fn instruction(self) -> Vec<u8> {
        // Neither prefix may redirect the implicit stack reads away from SS.
        // A fault must restart at the first prefix, not at the RETF opcode.
        let mut bytes = vec![0x26, 0x3E];
        match self {
            Self::Plain => bytes.push(0xCB),
            Self::Immediate(cleanup) => {
                bytes.push(0xCA);
                bytes.extend_from_slice(&cleanup.to_le_bytes());
            }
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
}

impl Fixture {
    fn new(encoding: Encoding, level: u8, selector: u16, offset: u16, access: u8, sp: u16) -> Self {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        [
            cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
        ] = [0xA55A, 0x1234, 0x2345, 0x3456, sp, 0x4567, 0x5678, 0x6789];
        for (reg, value, base, rights) in [
            (SegmentReg::Cs, 0x0010, 0x10000, 0x9B),
            (SegmentReg::Ds, 0x0018, 0x20000, 0x93),
            (SegmentReg::Es, 0x0020, 0x30000, 0x93),
            (SegmentReg::Ss, 0x0028, 0x40000, 0x93),
        ] {
            cpu.set_segment_state(
                reg,
                SegmentState::from_descriptor(
                    value | u16::from(level),
                    SegmentDescriptor {
                        base,
                        limit: 0xFFFF,
                        access: rights | (level << 5),
                    },
                ),
            );
        }
        cpu.ip = 0x0100;
        cpu.flags = 0x4FD7; // NT is set; RETF must not consume flags or follow a task link.
        cpu.msw = 0xFFF1;
        cpu.cpl = level;
        cpu.gdtr.base = 0x50000;
        cpu.gdtr.limit = 0x002F;
        let mut memory = vec![0xCC; 0x60000];
        let instruction = encoding.instruction();
        memory[0x10100..0x10100 + instruction.len()].copy_from_slice(&instruction);
        let stack = 0x40000 + usize::from(sp);
        memory[stack..stack + 2].copy_from_slice(&offset.to_le_bytes());
        memory[stack + 2..stack + 4].copy_from_slice(&selector.to_le_bytes());
        // Return entry 1: base 30003h, limit 1234h. The caller's current CS
        // has a different selector/base, exposing updates to the wrong cache
        // or descriptor. Other table bytes remain sentinels.
        memory[0x50008..0x50010].copy_from_slice(&[0x34, 0x12, 3, 0, 3, access, 0, 0]);
        memory[0x30003 + usize::from(offset)] = 0x90; // NOP at the return target.
        Self {
            cpu,
            memory,
            encoding,
            selector,
            offset,
            access,
        }
    }

    fn assert_success(&mut self) {
        let mut expected = CpuSnapshot::new(&self.cpu);
        // Calculate the architectural modulo-65536 result using a wider type,
        // including cleanup counts whose addition would overflow host u16.
        expected.general[4] =
            (u32::from(self.cpu.sp) + 4 + u32::from(self.encoding.cleanup_bytes())) as u16;
        expected.ip = self.offset;
        expected.segments[0] = (self.selector, Some((0x30003, 0x1234, self.access)));
        let mut expected_memory = self.memory.clone();
        expected_memory[0x5000D] = self.access | 1;

        assert!(
            matches!(
                self.cpu.step(self.memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ),
            "{:?}: expected a successful same-level return",
            self.encoding
        );
        self.assert_loaded_state(expected);
        assert!(
            self.memory == expected_memory,
            "{:?}: only the return descriptor's accessed bit may change; the frame must remain intact",
            self.encoding
        );

        // Fetch from the installed descriptor base. A one-byte NOP also
        // permits checking an offset exactly at the inclusive code limit.
        assert!(matches!(
            self.cpu.step(self.memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        expected.ip = self.offset + 1;
        self.assert_loaded_state(expected);
        assert!(self.memory == expected_memory);
    }

    fn assert_loaded_state(&self, mut expected: CpuSnapshot) {
        let mut actual = CpuSnapshot::new(&self.cpu);
        // Assert the architectural A-bit in descriptor memory separately;
        // tolerate either cached A-bit representation, but no other changes.
        for state in [&mut actual, &mut expected] {
            if let Some((_, _, access)) = &mut state.segments[0].1 {
                *access &= !1;
            }
        }
        assert_eq!(
            actual, expected,
            "{:?}, selector={:04X}, access={:02X}",
            self.encoding, self.selector, self.access
        );
    }

    fn assert_guest_fault(&mut self, vector: u8) {
        let before = CpuSnapshot::new(&self.cpu);
        let original_memory = self.memory.clone();
        let result = self
            .cpu
            .step(self.memory.as_mut_slice())
            .expect("a rejected return must report a guest fault, not a host error");
        assert!(
            matches!(result, CpuStepResult::Fault { fault, restart_ip, .. }
            if fault.vector() == vector && restart_ip == before.ip),
            "{:?}, selector={:04X}, access={:02X}, offset={:04X}: expected vector {vector} at the first prefix",
            self.encoding,
            self.selector,
            self.access,
            self.offset
        );
        assert_eq!(
            CpuSnapshot::new(&self.cpu),
            before,
            "{:?}: a fault must preserve registers, flags, tables and caches",
            self.encoding
        );
        assert!(
            self.memory == original_memory,
            "{:?}: a fault must leave the stack and descriptor accessed bits untouched",
            self.encoding
        );
    }
}

#[test]
fn same_level_retf_loads_code_preserves_privilege_and_flags_and_applies_cleanup() {
    for encoding in ENCODINGS {
        for level in 0..=3 {
            for access in [
                0x98 | (level << 5), // Execute-only nonconforming code.
                0x9A | (level << 5), // Readable code, accessed bit initially clear.
                0x9B | (level << 5), // Accessed bit already set.
                0x9D,                // Execute-only conforming code at DPL 0.
                0x9F,                // Readable conforming code at DPL 0.
            ] {
                for offset in [0x0020, 0x1234] {
                    Fixture::new(
                        encoding,
                        level,
                        0x0008 | u16::from(level),
                        offset,
                        access,
                        0x0801,
                    )
                    .assert_success();
                }
            }
        }
    }
}

#[test]
fn same_level_retf_rejected_targets_preserve_cpu_state_and_memory() {
    for encoding in ENCODINGS {
        for level in 0..=3 {
            // All four null selectors, with RPL equal to CPL.
            Fixture::new(encoding, level, u16::from(level), 0x0020, 0x9A, 0x0800)
                .assert_guest_fault(13);
        }
        for (level, selector, offset, access, vector) in [
            (3, 0x0008, 0x0020, 0x9A, 13), // Returning to a lower RPL is forbidden.
            (0, 0x0008, 0x0020, 0x92, 13), // Data is not executable.
            (0, 0x0008, 0x0020, 0x82, 13), // A system descriptor is not code.
            (0, 0x0008, 0x0020, 0xFA, 13), // Nonconforming DPL differs from CPL.
            (3, 0x000B, 0x0020, 0x9A, 13), // Nonconforming DPL below CPL is also invalid.
            (0, 0x0008, 0x0020, 0xFE, 13), // Conforming DPL exceeds CPL.
            (0, 0x0008, 0x0020, 0x1A, 11), // Valid code, but not present.
            (0, 0x0008, 0x1235, 0x9A, 13), // IP exceeds the inclusive limit.
            (0, 0x0008, 0x1235, 0x1A, 11), // Presence check precedes IP limit.
            (0, 0x0008, 0x0020, 0x7A, 13), // Privilege check precedes presence.
        ] {
            Fixture::new(encoding, level, selector, offset, access, 0x0800)
                .assert_guest_fault(vector);
        }
        let mut f = Fixture::new(encoding, 0, 0x0008, 0x0020, 0x9A, 0x0800);
        f.cpu.gdtr.limit = 0x000E; // Entry 1 needs all eight bytes through offset F.
        f.assert_guest_fault(13);
    }
}

#[test]
fn same_level_retf_source_stack_faults_precede_return_selector_checks() {
    for encoding in ENCODINGS {
        for (sp, limit, access) in [
            (0x0800, 0x0800, 0x93), // The first word crosses the limit.
            (0x0800, 0x0802, 0x93), // Only three frame bytes fit.
            (0x0800, 0x0800, 0x97), // Expand-down stacks exclude the limit.
            (0xFFFD, 0xFFFF, 0x93), // The four-byte frame cannot wrap at FFFF.
            (0xFFFE, 0xFFFF, 0x93),
            (0xFFFF, 0xFFFF, 0x93),
        ] {
            let mut f = Fixture::new(encoding, 0, 0x0000, 0x0020, 0x9A, sp);
            let cache = f.cpu.ss.cache.as_mut().unwrap();
            cache.limit = limit;
            cache.access = access;
            // Null CS would cause #GP if checked first; the source span must
            // instead fault with #SS before installing state or setting A.
            f.assert_guest_fault(12);
        }
    }
}

#[test]
fn same_level_retf_frame_ending_at_ffff_supports_wrapping_cleanup() {
    for encoding in ENCODINGS {
        for expand_down in [false, true] {
            let mut f = Fixture::new(encoding, 0, 0x0008, 0x0020, 0x9A, 0xFFFC);
            if expand_down {
                let cache = f.cpu.ss.cache.as_mut().unwrap();
                cache.access = 0x97;
                cache.limit = 0x7FFF;
            }
            f.assert_success();
            assert_eq!(f.cpu.sp, encoding.cleanup_bytes(), "{:?}", encoding);
        }
    }
}

#[test]
fn same_level_retf_truncated_frame_preserves_sp_and_segment_caches() {
    for encoding in ENCODINGS {
        for available in 0..4 {
            let mut f = Fixture::new(encoding, 0, 0x0008, 0x0020, 0x9A, 0x0800);
            f.memory.truncate(0x40800 + available);
            let mut expected = CpuSnapshot::new(&f.cpu);
            // Host memory errors propagate after decoding; they do not go
            // through the guest fault path that restores the instruction IP.
            expected.ip += encoding.instruction().len() as u16;
            let original_memory = f.memory.clone();

            assert!(
                matches!(
                    f.cpu.step(f.memory.as_mut_slice()),
                    Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
                ),
                "{:?}, available={available}: expected a host bounds error",
                encoding
            );

            assert_eq!(
                CpuSnapshot::new(&f.cpu),
                expected,
                "{:?}, available={available}: preserve state except the decoded IP",
                encoding
            );
            assert!(
                f.memory == original_memory,
                "{:?}, available={available}: preserve memory",
                encoding
            );
        }
    }
}
