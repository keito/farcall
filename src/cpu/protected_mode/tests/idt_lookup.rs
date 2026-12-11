use crate::cpu::tests::support::CpuSnapshot;
use crate::cpu::{Cpu, CpuError, CpuFault, CpuModel};

// Intel 80286/80287 PRM (1987), PDF pp. 163-164 (printed 9-1/9-2)
// and p. 168, Table 9-1 (printed 9-6). The table limit is inclusive.
// These calls concern instruction-related events: EXT=0. Successful reads
// include entries above and straddling the 1 MiB boundary.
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

fn check_gp(cpu: &Cpu, memory: &mut [u8], vector: u8, code: u16) {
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
fn idt_lookup_reads_relocated_entries_at_exact_inclusive_limits_without_changing_state() {
    for (base, vector, offset) in [
        (0, 0, 0),              // Vector zero is a valid IDT entry.
        (0x10003, 13, 0x0068),  // Relocated, unaligned table.
        (0x1FFFD, 0, 0),        // Entry crosses a physical 64-KiB boundary.
        (0x10003, 255, 0x07F8), // Highest interrupt vector.
        (0xFFFFD, 0, 0),        // Entry crosses the 1 MiB boundary.
        (0x100003, 13, 0x0068), // Entire entry is above 1 MiB.
    ] {
        let cpu = fixture(base, offset + 7);
        let address = base as usize + usize::from(offset);
        let mut memory = vec![0xCC; (address + 8).max(0x21000)];
        memory[address..address + 8].copy_from_slice(&DESCRIPTOR);
        let before = CpuSnapshot::new(&cpu);
        assert_eq!(
            cpu.read_idt_descriptor_bytes(memory.as_mut_slice(), vector)
                .unwrap(),
            DESCRIPTOR
        );
        assert_eq!(CpuSnapshot::new(&cpu), before);
    }
}

#[test]
fn idt_lookup_rejects_incomplete_or_outside_entries_with_idt_codes_before_reading_memory() {
    for (vector, limit, code) in [
        (0, 6, 0x0002),
        (13, 0x006E, 0x006A),
        (255, 0x07FE, 0x07FA), // Each entry is one byte short.
        (13, 0, 0x006A),       // Entry starts completely outside the table.
    ] {
        let cpu = fixture(0x10003, limit);
        check_gp(&cpu, &mut [], vector, code);
    }
}

#[test]
fn idt_lookup_reports_host_memory_error_when_the_last_valid_entry_byte_is_unbacked() {
    let cpu = fixture(0x10003, 0x6F);
    let before = CpuSnapshot::new(&cpu);
    let mut memory = vec![0xCC; 0x10072]; // Entry ends at physical 10072h inclusive.
    assert!(matches!(
        cpu.read_idt_descriptor_bytes(memory.as_mut_slice(), 13),
        Err(CpuError::MemoryError(_))
    ));
    assert_eq!(CpuSnapshot::new(&cpu), before);
}
