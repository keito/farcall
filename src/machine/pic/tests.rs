use super::{MachineModel, Pic, Pic8259, PicPort};

fn at_pic_with_irq12_enabled(base: u8) -> Pic {
    let mut pic = Pic::new(MachineModel::IbmAt);
    pic.write(0xA0, 0x11);
    for value in [base, 0x02, 0x01, 0xEF] {
        pic.write(0xA1, value); // Cascade on IRQ2, 8086 mode, unmask IRQ12.
    }
    pic
}

#[test]
fn masking_irq12_before_acknowledge_yields_spurious_irq15_and_preserves_irq12() {
    let mut pic = at_pic_with_irq12_enabled(0x28);
    pic.set_irq_line(12, true);
    pic.write(0xA1, 0xFF);
    assert!(pic.interrupt_pending());
    assert_eq!(pic.acknowledge().unwrap(), 0x2F);
    pic.write(0x20, 0x0B);
    pic.write(0xA0, 0x0B);
    assert_eq!(pic.read(0x20), 1 << 2);
    assert_eq!(pic.read(0xA0), 0);

    pic.write(0x20, 0x20); // Only the primary needs an EOI.
    assert!(!pic.interrupt_pending());
    pic.write(0xA1, 0xEF);
    assert!(pic.interrupt_pending());
    assert_eq!(pic.acknowledge().unwrap(), 0x2C);
}

#[test]
fn at_irq12_uses_the_secondary_vector_and_requires_both_eois() {
    let mut pic = at_pic_with_irq12_enabled(0x70);
    pic.set_irq_line(12, true);
    assert_eq!(pic.acknowledge().unwrap(), 0x74);
    pic.write(0x20, 0x0B); // Read the in-service registers.
    pic.write(0xA0, 0x0B);
    assert_eq!(pic.read(0x20), 1 << 2);
    assert_eq!(pic.read(0xA0), 1 << 4);

    // A second mouse byte arrives while the first is still being serviced.
    pic.set_irq_line(12, false);
    pic.set_irq_line(12, true);
    pic.write(0xA0, 0x20);
    assert!(!pic.interrupt_pending());
    pic.write(0x20, 0x20);
    assert!(pic.interrupt_pending());
    assert_eq!(pic.acknowledge().unwrap(), 0x74);
}

// Port initialization plus the fixed-priority, edge-triggered model with
// explicit EOI. The priority tests configure IMR directly to isolate arbitration.

#[test]
fn initialization_consumes_only_the_icws_requested_by_icw1_before_accepting_masks() {
    // Intel 8259A datasheet, PDF page 10, Figure 6: ICW3 is present when
    // SNGL=0; ICW4 is present when IC4=1. Initialization clears IMR.
    // https://www.pcjs.org/documents/datasheets/intel/INTEL_8259A_PIC.pdf#page=10
    for (icw1, data_words) in [
        (0x11, &[0x20, 0x04, 0x01][..]), // Cascaded, ICW4 required: PM286.
        (0x13, &[0x20, 0x01][..]),       // Single controller, ICW4 required.
        (0x10, &[0x20, 0x04][..]),       // Cascaded, no ICW4.
        (0x12, &[0x20][..]),             // Single controller, no ICW4.
    ] {
        let mut pic = Pic8259::new();
        pic.write(PicPort::Data, 0xFF);
        pic.write(PicPort::Command, icw1);
        assert_eq!(pic.read(PicPort::Data), 0, "ICW1 clears the interrupt mask");
        for &word in data_words {
            pic.write(PicPort::Data, word);
            assert_eq!(
                pic.read(PicPort::Data),
                0,
                "ICW1={icw1:02X}, initialization word {word:02X} must not set IMR"
            );
        }
        pic.write(PicPort::Data, 0xFE);
        assert_eq!(
            pic.read(PicPort::Data),
            0xFE,
            "the first OCW1 must set the mask"
        );
        if icw1 & 1 != 0 {
            // These sequences explicitly select 8086 mode in ICW4.
            pic.set_irq_line(0, true);
            assert!(pic.interrupt_pending());
            assert_eq!(pic.acknowledge().unwrap(), 0x20);
            pic.write(PicPort::Command, 0x20); // Non-specific EOI via the command port.
            assert!(!pic.interrupt_pending());
        }
    }
}

#[test]
fn new_pic_has_no_pending_interrupt_and_idle_eoi_is_harmless() {
    let mut pic = Pic8259::new();
    assert!(!pic.interrupt_pending());
    pic.end_interrupt(None);
    for irq in 0..8 {
        pic.set_irq_line(irq, false);
        pic.end_interrupt(Some(irq));
    }
    assert!(!pic.interrupt_pending());
    assert_eq!(pic.isr, 0);
}

#[test]
fn each_irq_maps_to_its_pc_vector_and_polling_does_not_consume_it() {
    for (irq, vector) in (0..8).zip(0x08..=0x0F) {
        let mut pic = Pic8259::new();
        pic.set_irq_line(irq, true);
        for _ in 0..3 {
            assert!(pic.interrupt_pending());
        }
        assert_eq!(pic.acknowledge().unwrap(), vector);
        assert_eq!(pic.irr, 0);
        assert_eq!(pic.isr, 1 << irq);
        assert!(!pic.interrupt_pending());
    }
}

#[test]
fn simultaneous_requests_are_serviced_in_priority_order_without_loss() {
    let mut pic = Pic8259::new();
    for irq in (0..8).rev() {
        pic.set_irq_line(irq, true);
    }
    for vector in 0x08..=0x0F {
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge().unwrap(), vector);
        assert!(
            !pic.interrupt_pending(),
            "lower priorities must wait for EOI"
        );
        pic.end_interrupt(None);
    }
    assert!(!pic.interrupt_pending());
}

#[test]
fn held_high_line_does_not_retrigger_until_a_new_rising_edge() {
    for irq in 0..8 {
        let mut pic = Pic8259::new();
        pic.set_irq_line(irq, true);
        pic.acknowledge().unwrap();
        pic.end_interrupt(Some(irq));
        for _ in 0..3 {
            pic.set_irq_line(irq, true);
            assert!(!pic.interrupt_pending());
        }
        pic.set_irq_line(irq, false);
        assert!(!pic.interrupt_pending());
        pic.set_irq_line(irq, true);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge().unwrap(), 0x08 + irq);
    }
}

#[test]
fn new_edge_during_service_waits_for_eoi_and_is_not_lost() {
    for irq in 0..8 {
        let mut pic = Pic8259::new();
        pic.set_irq_line(irq, true);
        pic.acknowledge().unwrap();
        pic.set_irq_line(irq, false);
        pic.set_irq_line(irq, true);
        assert!(!pic.interrupt_pending());
        pic.end_interrupt(None);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge().unwrap(), 0x08 + irq);
        pic.end_interrupt(None);
        assert!(!pic.interrupt_pending());
    }
}

#[test]
fn mask_preserves_requests_until_they_are_unmasked() {
    let mut pic = Pic8259::new();
    pic.imr = 0xFF;
    for irq in 0..8 {
        pic.set_irq_line(irq, true);
    }
    assert!(!pic.interrupt_pending());

    // Unmask one at a time, including lower-priority requests while higher
    // requests remain pending but masked.
    for irq in (0..8).rev() {
        pic.imr = !(1 << irq);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge().unwrap(), 0x08 + irq);
        pic.end_interrupt(None);
        assert!(!pic.interrupt_pending());
    }
    pic.imr = 0;
    assert!(!pic.interrupt_pending());
}

#[test]
fn in_service_priority_blocks_same_and_lower_but_allows_higher_irqs() {
    for active in 0..8 {
        for requested in 0..8 {
            let mut pic = Pic8259::new();
            pic.set_irq_line(active, true);
            pic.acknowledge().unwrap();
            pic.set_irq_line(requested, false);
            pic.set_irq_line(requested, true);
            assert_eq!(
                pic.interrupt_pending(),
                requested < active,
                "in service: IRQ{active}, requested: IRQ{requested}"
            );
            if requested >= active {
                pic.end_interrupt(Some(active));
                assert!(pic.interrupt_pending());
            }
            assert_eq!(pic.acknowledge().unwrap(), 0x08 + requested);
        }
    }
}

#[test]
fn nonspecific_eoi_unwinds_nested_service_in_priority_order() {
    let mut pic = Pic8259::new();
    pic.set_irq_line(6, true);
    assert_eq!(pic.acknowledge().unwrap(), 0x0E);
    pic.set_irq_line(1, true);
    assert_eq!(pic.acknowledge().unwrap(), 0x09);
    pic.set_irq_line(3, true);
    assert!(!pic.interrupt_pending());

    pic.end_interrupt(None);
    assert_eq!(pic.isr, 0x40, "IRQ6 remains in service after IRQ1's EOI");
    assert!(pic.interrupt_pending());
    assert_eq!(pic.acknowledge().unwrap(), 0x0B);
    pic.end_interrupt(None);
    assert_eq!(pic.isr, 0x40);
    pic.end_interrupt(None);
    assert_eq!(pic.isr, 0);
    assert!(!pic.interrupt_pending());
}

#[test]
fn specific_eoi_clears_only_the_named_in_service_irq() {
    let mut pic = Pic8259::new();
    pic.set_irq_line(6, true);
    pic.acknowledge().unwrap();
    pic.set_irq_line(1, true);
    pic.acknowledge().unwrap();
    pic.set_irq_line(3, true);

    pic.end_interrupt(Some(3)); // Pending, but not in service.
    assert_eq!(pic.isr, 0x42);
    assert!(!pic.interrupt_pending());
    pic.end_interrupt(Some(6));
    assert_eq!(pic.isr, 0x02);
    assert!(!pic.interrupt_pending());
    pic.end_interrupt(Some(1));
    assert!(pic.interrupt_pending());
    assert_eq!(
        pic.acknowledge().unwrap(),
        0x0B,
        "EOI must not erase a pending request"
    );
}

#[test]
fn masking_an_in_service_irq_does_not_release_its_priority_block() {
    let mut pic = Pic8259::new();
    pic.set_irq_line(1, true);
    pic.acknowledge().unwrap();
    pic.imr = 0x02;
    pic.set_irq_line(6, true);
    assert!(!pic.interrupt_pending());
    // Normal mask mode: EOI still clears the masked in-service IRQ.
    pic.end_interrupt(None);
    assert!(pic.interrupt_pending());
    assert_eq!(pic.acknowledge().unwrap(), 0x0E);
}
