use crate::memory::{MemoryError, SegmentedAddr, write_byte, write_segmented_word};

pub(crate) trait CpuValue: Copy {
    const BYTE_LEN: usize;
    fn from_le_bytes(bytes: &[u8]) -> Self;
    fn is_zero(self) -> bool;
    fn is_negative(self) -> bool;
    fn low_byte(self) -> u8;
    fn write(self, memory: &mut [u8], address: SegmentedAddr) -> Result<(), MemoryError>;
}

impl CpuValue for u8 {
    const BYTE_LEN: usize = 1;

    fn from_le_bytes(bytes: &[u8]) -> Self {
        bytes[0]
    }

    fn is_zero(self) -> bool {
        self == 0
    }

    fn is_negative(self) -> bool {
        self & (1 << 7) != 0
    }

    fn low_byte(self) -> u8 {
        self
    }

    fn write(self, memory: &mut [u8], address: SegmentedAddr) -> Result<(), MemoryError> {
        write_byte(memory, address.to_physical(), self)
    }
}

impl CpuValue for u16 {
    const BYTE_LEN: usize = 2;

    fn from_le_bytes(bytes: &[u8]) -> Self {
        u16::from_le_bytes([bytes[0], bytes[1]])
    }

    fn is_zero(self) -> bool {
        self == 0
    }

    fn is_negative(self) -> bool {
        self & (1 << 15) != 0
    }

    fn low_byte(self) -> u8 {
        self as u8
    }

    fn write(self, memory: &mut [u8], address: SegmentedAddr) -> Result<(), MemoryError> {
        write_segmented_word(memory, address, self)
    }
}
