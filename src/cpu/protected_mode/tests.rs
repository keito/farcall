use super::SegmentDescriptor;

mod cs;
mod ds_es;
mod far_call;
mod far_return;
mod iret;
mod mov_ds_es;
mod pop_segment;
mod tss_stack;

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
