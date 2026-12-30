//! CRC32C (Castagnoli) checksum used by pages and WAL frames.
//!
//! Implemented from scratch so the core storage layer stays dependency-free.

const POLYNOMIAL: u32 = 0x82F6_3B78;

const fn make_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ POLYNOMIAL;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const TABLE: [u32; 256] = make_table();

/// Computes the CRC32C checksum of the concatenation of `parts`.
pub fn crc32c_parts(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &byte in *part {
            let index = ((crc ^ byte as u32) & 0xFF) as usize;
            crc = (crc >> 8) ^ TABLE[index];
        }
    }
    !crc
}

/// Computes the CRC32C checksum of `data`.
pub fn crc32c(data: &[u8]) -> u32 {
    crc32c_parts(&[data])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_standard_check_value() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn empty_input_is_zero() {
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn parts_equal_concatenation() {
        assert_eq!(crc32c_parts(&[b"1234", b"56789"]), crc32c(b"123456789"));
    }
}
