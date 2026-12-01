use super::super::protected_mode::SegmentDescriptor;

// Intel 80286/80287 Programmer's Reference Manual (1987), Figure 6-3 and
// Appendix B's access-rights table. A 286 code/data descriptor has a 16-bit
// limit at bytes 0..1, a 24-bit base at bytes 2..4, and access rights at byte 5.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=115
// These are raw field-decoding tests, not segment-loading or access checks.
// Reserved bytes 6..7 are zero; no 386 granularity/default-size flags are used.

fn check(bytes: [u8; 8], base: u32, limit: u16, access: u8) {
    let descriptor = SegmentDescriptor::decode(bytes);
    assert_eq!(descriptor.base, base, "base from {bytes:02X?}");
    assert_eq!(descriptor.limit, limit, "limit from {bytes:02X?}");
    assert_eq!(descriptor.access, access, "access from {bytes:02X?}");
}

#[test]
fn segment_descriptor_distinct_bytes_decode_little_endian_fields_at_correct_offsets() {
    check(
        [0x34, 0x12, 0x78, 0x56, 0xAB, 0x9A, 0x00, 0x00],
        0xAB5678,
        0x1234,
        0x9A,
    );
    check(
        [0xCD, 0xEF, 0x12, 0x34, 0x56, 0x92, 0x00, 0x00],
        0x563412,
        0xEFCD,
        0x92,
    );
}

#[test]
fn segment_descriptor_base_boundaries_retain_all_24_bits_without_sign_extension() {
    // Literal byte patterns and expectations independently specify carries
    // between base bytes, the signed boundary, and the largest 24-bit base.
    for (base_bytes, expected) in [
        ([0x00, 0x00, 0x00], 0x000000),
        ([0x01, 0x00, 0x00], 0x000001),
        ([0xFF, 0x00, 0x00], 0x0000FF),
        ([0x00, 0x01, 0x00], 0x000100),
        ([0xFF, 0xFF, 0x00], 0x00FFFF),
        ([0x00, 0x00, 0x01], 0x010000),
        ([0xFF, 0xFF, 0x0F], 0x0FFFFF),
        ([0x00, 0x00, 0x10], 0x100000),
        ([0xFF, 0xFF, 0x7F], 0x7FFFFF),
        ([0x00, 0x00, 0x80], 0x800000),
        ([0xFE, 0xFF, 0xFF], 0xFFFFFE),
        ([0xFF, 0xFF, 0xFF], 0xFFFFFF),
    ] {
        for access in [0x92, 0x9A] {
            // Present writable data / readable code.
            check(
                [
                    0xA5,
                    0x5A,
                    base_bytes[0],
                    base_bytes[1],
                    base_bytes[2],
                    access,
                    0,
                    0,
                ],
                expected,
                0x5AA5,
                access,
            );
        }
    }
}

#[test]
fn segment_descriptor_limit_boundaries_preserve_the_encoded_inclusive_limit() {
    // Store the encoded limit itself: zero must stay zero and FFFFh must
    // stay FFFFh, rather than computing a segment size and overflowing u16.
    for (limit_bytes, expected) in [
        ([0x00, 0x00], 0x0000),
        ([0x01, 0x00], 0x0001),
        ([0xFF, 0x00], 0x00FF),
        ([0x00, 0x01], 0x0100),
        ([0xFF, 0x7F], 0x7FFF),
        ([0x00, 0x80], 0x8000),
        ([0xFE, 0xFF], 0xFFFE),
        ([0xFF, 0xFF], 0xFFFF),
    ] {
        for (base_bytes, base) in [([0, 0, 0], 0), ([0xFF, 0xFF, 0xFF], 0xFFFFFF)] {
            check(
                [
                    limit_bytes[0],
                    limit_bytes[1],
                    base_bytes[0],
                    base_bytes[1],
                    base_bytes[2],
                    0x92,
                    0,
                    0,
                ],
                base,
                expected,
                0x92,
            );
        }
    }
}

#[test]
fn segment_descriptor_code_and_data_access_bytes_preserve_every_attribute_bit() {
    // S=1 throughout. Exercise both P values, all four DPLs, both A values,
    // and all code/data combinations (ED/W for data, C/R for code).
    // A decoder must retain a not-present descriptor's fields too; deciding
    // whether a selector can be loaded belongs to later protection checks.
    let types = [
        (0x10, "expand-up read-only data"),
        (0x11, "accessed expand-up read-only data"),
        (0x12, "expand-up writable data"),
        (0x13, "accessed expand-up writable data"),
        (0x14, "expand-down read-only data"),
        (0x15, "accessed expand-down read-only data"),
        (0x16, "expand-down writable data"),
        (0x17, "accessed expand-down writable data"),
        (0x18, "nonconforming execute-only code"),
        (0x19, "accessed nonconforming execute-only code"),
        (0x1A, "nonconforming readable code"),
        (0x1B, "accessed nonconforming readable code"),
        (0x1C, "conforming execute-only code"),
        (0x1D, "accessed conforming execute-only code"),
        (0x1E, "conforming readable code"),
        (0x1F, "accessed conforming readable code"),
    ];
    for present in [0x00, 0x80] {
        for dpl in [0x00, 0x20, 0x40, 0x60] {
            for (kind, name) in types {
                let access = present | dpl | kind;
                let bytes = [0x34, 0x12, 0xEF, 0xCD, 0xAB, access, 0, 0];
                let descriptor = SegmentDescriptor::decode(bytes);
                assert_eq!(
                    descriptor.access, access,
                    "{name}, P={present:02X}, DPL={dpl:02X}"
                );
                assert_eq!((descriptor.base, descriptor.limit), (0xABCDEF, 0x1234));
            }
        }
    }
}
