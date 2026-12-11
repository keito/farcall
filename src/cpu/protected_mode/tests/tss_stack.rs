use super::super::{Cpu, SegmentDescriptor};
use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{CpuError, CpuFault, CpuModel, SegmentState};

// Candidate SS validation for inter-level CALL: Intel 80286/80287 PRM,
// PDF page 233 (B-25). These tests do not install SS or deliver exceptions.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=233

#[derive(Clone, Copy)]
enum Table {
    Gdt,
    Ldt,
    LdtEntryZero,
}

const TABLES: [Table; 3] = [Table::Gdt, Table::Ldt, Table::LdtEntryZero];

struct Fixture {
    cpu: Cpu,
    memory: Vec<u8>,
    selector: u16,
    entry: usize,
    level: u8,
}

impl Fixture {
    fn new(table: Table, level: u8, access: u8) -> Self {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.msw = 0xFFF1;
        cpu.cpl = 3; // Validation must use the destination level, not current CPL.
        cpu.flags = 0x3202;
        cpu.sp = 0x7FFE;
        cpu.ip = 0x1234;
        cpu.gdtr.base = 0x20003;
        cpu.gdtr.limit = 0x0017;
        cpu.ldtr = SegmentState::from_descriptor(
            0x0018,
            SegmentDescriptor {
                base: 0x30005,
                limit: 0x000F,
                access: 0x82,
            },
        );
        let (selector, entry) = match table {
            Table::Gdt => (0x0010, 0x20013),
            Table::Ldt => (0x000C, 0x3000D),
            Table::LdtEntryZero => (0x0004, 0x30005),
        };
        let mut memory = vec![0xCC; 0x40000];
        // A=0 is deliberate: validation must not mark the descriptor accessed.
        memory[entry..entry + 8].copy_from_slice(&[0x34, 0x12, 0x78, 0x56, 0x04, access, 0, 0]);
        Self {
            cpu,
            memory,
            selector: selector | u16::from(level),
            entry,
            level,
        }
    }

    fn validate(&mut self) -> Result<SegmentDescriptor, CpuError> {
        observe(&self.cpu, &mut self.memory, self.selector, self.level)
    }
}

fn observe(
    cpu: &Cpu,
    memory: &mut [u8],
    selector: u16,
    level: u8,
) -> Result<SegmentDescriptor, CpuError> {
    let before = CpuSnapshot::new(cpu);
    let result = cpu.validate_ss_load_for_tss(memory, selector, level);
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "validation must preserve CPU state"
    );
    result
}

fn check_fault(result: Result<SegmentDescriptor, CpuError>, expected: (u8, u16)) {
    match result {
        Err(CpuError::Fault(fault)) => {
            let vector = fault.vector();
            let code = match fault {
                CpuFault::InvalidTSS(code) | CpuFault::StackSegment(code) => code,
                other => panic!("expected #TS or #SS, got {other}"),
            };
            assert_eq!((vector, code), expected);
        }
        Err(error) => panic!("expected guest fault {expected:?}, got {error}"),
        Ok(_) => panic!("expected guest fault {expected:?}, validation succeeded"),
    }
}

#[test]
fn tss_ss_accepts_writable_expand_up_and_down_segments_at_each_destination_level() {
    for table in TABLES {
        for level in 0..=2 {
            for kind in [0x92, 0x93, 0x96, 0x97] {
                let access = kind | (level << 5);
                let mut f = Fixture::new(table, level, access);
                let descriptor = f.validate().unwrap();
                assert_eq!(
                    (descriptor.base, descriptor.limit, descriptor.access),
                    (0x045678, 0x1234, access)
                );
                assert_eq!(f.memory[f.entry + 5], access);
            }
        }
    }
}

#[test]
fn tss_ss_rejects_null_selectors_before_table_or_memory_access() {
    let mut f = Fixture::new(Table::Gdt, 0, 0x92);
    f.cpu.gdtr.base = 0xFFFFFF;
    for selector in 0..=3 {
        check_fault(observe(&f.cpu, &mut [], selector, 0), (10, 0));
    }
}

#[test]
fn tss_ss_rejects_rpl_and_dpl_mismatches_even_when_segment_is_absent() {
    for table in TABLES {
        for level in 0..=2 {
            for present in [0, 0x80] {
                for wrong_level in 0..=3 {
                    if wrong_level == level {
                        continue;
                    }
                    let mut f = Fixture::new(table, level, present | 0x12 | (level << 5));
                    f.selector = (f.selector & !3) | u16::from(wrong_level);
                    check_fault(f.validate(), (10, f.selector & 0xFFFC));

                    let mut f = Fixture::new(table, level, present | 0x12 | (wrong_level << 5));
                    check_fault(f.validate(), (10, f.selector & 0xFFFC));
                }
            }
        }
    }
}

#[test]
fn tss_ss_rejects_nonwritable_and_nondata_types_before_presence() {
    for table in TABLES {
        for present in [0, 0x80] {
            for kind in 0..=0x1F {
                if [0x12, 0x13, 0x16, 0x17].contains(&kind) {
                    continue;
                }
                let mut f = Fixture::new(table, 0, present | kind);
                check_fault(f.validate(), (10, f.selector & 0xFFFC));
            }
        }
    }
}

#[test]
fn tss_ss_reports_stack_fault_for_otherwise_valid_absent_segments() {
    for table in TABLES {
        for level in 0..=2 {
            for kind in [0x12, 0x13, 0x16, 0x17] {
                let mut f = Fixture::new(table, level, kind | (level << 5));
                check_fault(f.validate(), (12, f.selector & 0xFFFC));
            }
        }
    }
}

#[test]
fn tss_ss_converts_table_limit_and_unavailable_ldt_faults_to_invalid_tss() {
    for table in TABLES {
        let mut f = Fixture::new(table, 2, 0xD2);
        let short_limit = (f.selector & 0xFFF8) + 6;
        match table {
            Table::Gdt => f.cpu.gdtr.limit = short_limit,
            _ => f.cpu.ldtr.cache.as_mut().unwrap().limit = short_limit,
        }
        check_fault(
            observe(&f.cpu, &mut [], f.selector, f.level),
            (10, f.selector & 0xFFFC),
        );
    }
    for table in [Table::Ldt, Table::LdtEntryZero] {
        let mut f = Fixture::new(table, 1, 0xB2);
        f.cpu.ldtr = SegmentState::from_null_segment(0);
        check_fault(f.validate(), (10, f.selector & 0xFFFC));
    }
}

#[test]
fn tss_ss_preserves_host_memory_errors_instead_of_converting_them_to_invalid_tss() {
    for table in TABLES {
        for available in 0..8 {
            let mut f = Fixture::new(table, 0, 0x92);
            f.memory.truncate(f.entry + available);
            assert!(matches!(f.validate(), Err(CpuError::MemoryError(_))));
        }
    }
}
