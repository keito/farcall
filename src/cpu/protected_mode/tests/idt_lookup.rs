use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{Cpu, CpuError, CpuFault, CpuModel};

// Intel 80286/80287 PRM (1987), PDF pp. 163-164 (printed 9-1/9-2)
// and p. 168, Table 9-1 (printed 9-6). The table limit is inclusive.
// These calls concern instruction-related events: EXT=0. Successful reads
// stay below 1 MiB; 24-bit physical addressing is outside this test scope.
const DESCRIPTOR: [u8; 8] = [0x34, 0x12, 0x18, 0x00, 0x00, 0x86, 0x00, 0x00];

fn fixture(base: u32, limit: u16) -> Cpu {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.msw |= 1;
    cpu.cpl = 3;
    cpu.flags = 0x42D7;
    cpu.ip = 0x1234;
    cpu.sp = 0x7FFE;
    cpu.idtr.base = base;
    cpu.idtr.limit = limit;
    cpu.gdtr.base = 0xFFFFFF; // Must not use the GDT for this lookup.
    cpu.gdtr.limit = 0;
    cpu
}

fn check_gp(cpu: &Cpu, memory: &[u8], vector: u8, code: u16) {
    let before = CpuSnapshot::new(cpu);
    let result = cpu.read_idt_descriptor_bytes(memory, vector);
    assert_eq!(CpuSnapshot::new(cpu), before);
    assert!(
        matches!(&result, Err(CpuError::Fault(CpuFault::GeneralProtection(actual))) if *actual == code),
        "vector={vector:02X}, limit={:04X}: expected #GP({code:04X}), got {result:?}",
        cpu.idtr.limit
    );
}

#[test]
fn idt_lookup_reads_every_vector_at_an_exact_inclusive_limit_without_changing_state() {
    for base in [0, 0x10003, 0x1FFFD] {
        let mut memory = vec![0xCC; 0x21000];
        for vector in 0..=255u8 {
            let offset = u16::from(vector) * 8;
            let cpu = fixture(base, offset + 7);
            let address = base as usize + usize::from(offset);
            memory[address..address + 8].copy_from_slice(&DESCRIPTOR);
            let before = CpuSnapshot::new(&cpu);
            assert_eq!(
                cpu.read_idt_descriptor_bytes(&memory, vector).unwrap(),
                DESCRIPTOR
            );
            assert_eq!(CpuSnapshot::new(&cpu), before);
        }
    }
}

#[test]
fn idt_lookup_requires_all_eight_bytes_within_the_table_limit() {
    let memory = vec![0xCC; 0x21000];
    for (vector, offset, code) in [(0, 0, 2), (13, 0x68, 0x6A), (255, 0x7F8, 0x7FA)] {
        for available in 1..8 {
            let cpu = fixture(0x10003, offset + available - 1);
            check_gp(&cpu, &memory, vector, code);
        }
    }
}

#[test]
fn idt_lookup_table_limit_fault_identifies_the_vector_and_idt() {
    let memory = vec![0xCC; 0x21000];
    for (vector, code) in [(1, 0x000A), (13, 0x006A), (255, 0x07FA)] {
        let cpu = fixture(0x10003, 0);
        check_gp(&cpu, &memory, vector, code);
    }
}

#[test]
fn idt_lookup_checks_the_whole_entry_limit_before_reading_memory() {
    let cpu = fixture(0x10003, 0x6E); // Vector 13 needs bytes 68h through 6Fh.
    check_gp(&cpu, &[], 13, 0x006A);
}

#[test]
fn idt_lookup_valid_but_unbacked_entries_return_host_memory_errors() {
    let cpu = fixture(0x10003, 0x6F);
    let before = CpuSnapshot::new(&cpu);
    for available in 0..8 {
        let memory = vec![0xCC; 0x1006B + available];
        assert!(matches!(
            cpu.read_idt_descriptor_bytes(&memory, 13),
            Err(CpuError::MemoryError(_))
        ));
        assert_eq!(CpuSnapshot::new(&cpu), before);
    }
}
