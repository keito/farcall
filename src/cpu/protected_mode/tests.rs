use super::{InterruptGateDescriptor, SegmentDescriptor};

mod cs;
mod ds_es;
mod far_call;
mod far_return;
mod idt_lookup;
mod interrupt_gate;
mod iret;
mod mov_ds_es;
mod pop_segment;
mod tss_stack;

#[test]
fn interrupt_and_trap_gate_decoders_read_access_rights_from_byte_offset_five() {
    // Intel 80286/80287 PRM (1987), PDF p. 166 (printed 9-4), Figure 9-3.
    // Byte offset 4 is unused. The access byte at offset 5 contains P, DPL
    // and the gate type. Keep the unused byte zero and distinct from access.
    for access in [0x86, 0xA6, 0xC6, 0xE6, 0x87, 0xA7, 0xC7, 0xE7] {
        let gate = InterruptGateDescriptor::decode([0x34, 0x12, 0x78, 0x56, 0, access, 0, 0]);
        assert_eq!(gate.destination_offset, 0x1234);
        assert_eq!(gate.destination_selector, 0x5678);
        assert_eq!(gate.access, access, "gate access={access:02X}");
    }
}

#[test]
fn interrupt_and_trap_gate_type_checks_match_only_their_exact_system_types() {
    // Intel 80286/80287 PRM (1987), PDF p. 166 (printed 9-4), Figure 9-3.
    // Presence and DPL are independent of the gate type. Include absent
    // gates, and reject code/data descriptors with the same low four bits.
    let task_types = [0x05, 0x25, 0x45, 0x65, 0x85, 0xA5, 0xC5, 0xE5];
    let interrupt_types = [0x06, 0x26, 0x46, 0x66, 0x86, 0xA6, 0xC6, 0xE6];
    let trap_types = [0x07, 0x27, 0x47, 0x67, 0x87, 0xA7, 0xC7, 0xE7];
    for access in 0..=255u8 {
        let gate = InterruptGateDescriptor::decode([0, 0, 0, 0, 0, access, 0, 0]);
        assert_eq!(
            gate.is_task_gate(),
            task_types.contains(&access),
            "task gate: access={access:02X}"
        );
        assert_eq!(
            gate.is_interrupt_gate(),
            interrupt_types.contains(&access),
            "interrupt gate: access={access:02X}"
        );
        assert_eq!(
            gate.is_trap_gate(),
            trap_types.contains(&access),
            "trap gate: access={access:02X}"
        );
    }
}

#[test]
fn descriptor_is_data_requires_s_set_and_executable_clear() {
    let data_types = [0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17];
    for attributes in [0x00, 0x20, 0x40, 0x60, 0x80, 0xA0, 0xC0, 0xE0] {
        for kind in 0x00..=0x1F {
            let access = attributes | kind;
            let descriptor = SegmentDescriptor::decode([0, 0, 0, 0, 0, access, 0, 0]);
            assert_eq!(
                descriptor.is_data(),
                data_types.contains(&kind),
                "access={access:02X}"
            );
        }
    }
}

#[test]
fn descriptor_is_writable_data_rejects_read_only_data_code_and_system_descriptors() {
    let writable_data_types = [0x12, 0x13, 0x16, 0x17];
    for attributes in [0x00, 0x20, 0x40, 0x60, 0x80, 0xA0, 0xC0, 0xE0] {
        for kind in 0x00..=0x1F {
            let access = attributes | kind;
            let descriptor = SegmentDescriptor::decode([0, 0, 0, 0, 0, access, 0, 0]);
            assert_eq!(
                descriptor.is_writable_data(),
                writable_data_types.contains(&kind),
                "access={access:02X}"
            );
        }
    }
}
