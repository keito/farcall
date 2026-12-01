use super::super::{SegmentState, protected_mode::SegmentDescriptor};

#[test]
fn real_mode_segment_state_preserves_value_and_builds_paragraph_base() {
    for (value, base) in [
        (0x0000, 0x00000),
        (0x0001, 0x00010),
        (0x0003, 0x00030),
        (0x00FF, 0x00FF0),
        (0x0100, 0x01000),
        (0x1234, 0x12340),
        (0x7FFF, 0x7FFF0),
        (0x8000, 0x80000),
        (0xFFFE, 0xFFFE0),
        (0xFFFF, 0xFFFF0),
    ] {
        let state = SegmentState::from_real_mode_value(value);

        assert_eq!(state.value, value);
        let cache = state.cache.expect("every real-mode value is usable");
        assert_eq!(cache.base, base, "segment={value:04X}");
        assert_eq!(cache.limit, 0xFFFF, "segment={value:04X}");
    }
}

#[test]
fn real_mode_segment_state_has_valid_writable_expand_up_access_rights() {
    for value in [0x0000, 0x0003, 0x1234, 0x8000, 0xFFFF] {
        let state = SegmentState::from_real_mode_value(value);
        let cache = state.cache.expect("real-mode segments need a valid cache");

        assert!(cache.is_present(), "segment={value:04X}");
        assert!(cache.is_writable_data(), "segment={value:04X}");
        assert_eq!(cache.access & 0x04, 0, "use expand-up limit semantics");
        // Do not pin an exact byte: these tests require usable real-mode
        // access rights, without asserting an unverified Accessed bit value.
    }
}

#[test]
fn protected_mode_segment_state_preserves_selector_and_descriptor_fields() {
    // These constructors store an already-validated descriptor. In particular,
    // its base is independent of the visible selector's paragraph address.
    for selector in [0x0008, 0x0009, 0x000A, 0x000B, 0xFFF8, 0xFFFB] {
        for base in [0x000000, 0x123456, 0xFFFFFF] {
            for limit in [0x0000, 0x1234, 0xFFFF] {
                // Data, expand-down data, code, conforming code, and different
                // privilege/Accessed bits must survive without normalization.
                for access in [0x92, 0x93, 0x96, 0x9A, 0x9E, 0xF2, 0xFB, 0xFE] {
                    let state = SegmentState::from_protected_mode_descriptor(
                        selector,
                        SegmentDescriptor {
                            base,
                            limit,
                            access,
                        },
                    );

                    assert_eq!(state.value, selector, "retain RPL bits too");
                    let cache = state.cache.expect("retain the supplied descriptor");
                    assert_eq!(
                        (cache.base, cache.limit, cache.access),
                        (base, limit, access),
                        "selector={selector:04X}"
                    );
                }
            }
        }
    }
}

#[test]
fn null_segment_state_preserves_all_null_selector_values_without_a_cache() {
    for selector in 0x0000..=0x0003 {
        let state = SegmentState::from_null_segment(selector);

        assert_eq!(state.value, selector, "do not discard RPL bits");
        assert!(state.cache.is_none(), "null selector={selector:04X}");

        // The same visible value is usable in real mode. None represents an
        // unusable segment, rather than real mode or a zero base address.
        let real_mode = SegmentState::from_real_mode_value(selector);
        assert_eq!(real_mode.value, selector);
        assert!(real_mode.cache.is_some());
    }
}
