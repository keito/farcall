//! Shared FDC command and DMA setup for floppy read/write tests.

use super::Machine;
use crate::machine::fdc::{FdcDataRequest, FdcRequest};

pub(super) fn setup_dma(machine: &mut Machine, address: usize, byte_count: usize, mode: u8) {
    let count = u16::try_from(byte_count - 1).unwrap();
    machine.dma.write(0x0C, 0); // Reset the shared low/high-byte flip-flop.
    machine.dma.write(0x81, (address >> 16) as u8);
    for byte in (address as u16).to_le_bytes() {
        machine.dma.write(0x04, byte);
    }
    for byte in count.to_le_bytes() {
        machine.dma.write(0x05, byte);
    }
    machine.dma.write(0x0B, mode); // Channel 2, increment address.
    machine.dma.write(0x0A, 0x02); // Unmask channel 2.
}

pub(super) fn data_request(
    machine: &mut Machine,
    command: u8,
    drive: u8,
    [cylinder, head, sector]: [u8; 3],
    eot: u8,
) -> FdcDataRequest {
    // Use the command parser instead of constructing its private parser state.
    machine.fdc.write(0x3F2, 0x08); // Enable IRQ without generating a reset event.
    for byte in [
        command,
        (head << 2) | drive,
        cylinder,
        head,
        sector,
        2, // 512-byte sectors.
        eot,
        0x2A,
        0xFF,
    ] {
        machine.fdc.write(0x3F5, byte);
    }
    match machine.fdc.take_request().unwrap() {
        FdcRequest::Data(request) => request,
        FdcRequest::ReadId { .. } => panic!("expected a data request, got Read ID"),
    }
}

pub(super) fn completion_results(machine: &mut Machine) -> [u8; 7] {
    assert!(machine.fdc.irq_output(), "completion must raise IRQ");
    let results = std::array::from_fn(|_| {
        assert_eq!(machine.fdc.read(0x3F4), 0xD0);
        machine.fdc.read(0x3F5)
    });
    assert_eq!(machine.fdc.read(0x3F4), 0x80, "exactly seven result bytes");
    assert!(
        !machine.fdc.irq_output(),
        "reading results acknowledges IRQ"
    );
    results
}

pub(super) fn expect_dma_finished(machine: &Machine, address: usize, byte_count: usize) {
    assert_eq!(
        machine.dma.physical_address() as usize,
        (address & 0xF0000) | ((address + byte_count) & 0xFFFF),
        "DMA advances the offset without incrementing its page"
    );
    assert_eq!(
        machine.dma.count_bytes(),
        0x10000,
        "count underflows to FFFF"
    );
    assert!(
        machine.dma.is_masked(),
        "completed transfer masks channel 2"
    );
}

pub(super) fn expect_completion(machine: &mut Machine, drive: u8, chrn: [u8; 4]) {
    let results = completion_results(machine);
    // Check normal status and unit selection independently of ST0's HD bit.
    assert_eq!(results[0] & !0x04, drive, "ST0 status and drive");
    assert_eq!(&results[1..3], &[0, 0], "ST1/ST2 must report no error");
    assert_eq!(&results[3..], &chrn, "result C/H/R/N");
}
