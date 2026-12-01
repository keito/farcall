pub(crate) trait CpuValue: Copy {
    const BYTE_LEN: usize;
    type Bytes: AsRef<[u8]>;
    fn from_le_bytes(bytes: &[u8]) -> Self;
    fn to_le_bytes(self) -> Self::Bytes;
    fn is_zero(self) -> bool;
    fn is_negative(self) -> bool;
    fn low_byte(self) -> u8;
}

impl CpuValue for u8 {
    const BYTE_LEN: usize = 1;
    type Bytes = [u8; 1];

    fn from_le_bytes(bytes: &[u8]) -> Self {
        bytes[0]
    }

    fn to_le_bytes(self) -> Self::Bytes {
        [self]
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
}

impl CpuValue for u16 {
    const BYTE_LEN: usize = 2;
    type Bytes = [u8; 2];

    fn to_le_bytes(self) -> Self::Bytes {
        self.to_le_bytes()
    }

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
}
