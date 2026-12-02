//! Checksum algorithms and whole-stream integrity results.
//!
//! CRC-8, CRC-16, CRC-32 and MD5 can be updated incrementally. The shared
//! `Checksum` trait remains internal to the crate.

#[allow(dead_code)]
mod crc;
#[allow(dead_code)]
mod md5;

pub use crc::{Crc8, Crc16, Crc32};
pub use md5::Md5;

/// A checksum that consumes bytes incrementally.
///
/// Feeding a message in several calls gives the same result as one call with
/// the whole message. `CrcMonitorReader` uses
/// this trait to checksum bytes as they are read.
#[allow(dead_code)]
pub(crate) trait Checksum {
    /// Feeds `bytes` into the checksum.
    fn update(&mut self, bytes: &[u8]);
}

/// Outcome of a whole-stream integrity check that did not fail.
///
/// A mismatch is reported as
/// [`ErrorKind::ChecksumMismatch`](crate::ErrorKind::ChecksumMismatch) instead.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum IntegrityStatus {
    /// A present whole-stream checksum matched a complete, continuous decode.
    VerifiedOk,
    /// The format or this particular stream stores no whole-stream checksum.
    NotPresent,
    /// A checksum is present, but it was disabled or complete coverage was not established.
    NotChecked,
}

#[cfg(test)]
mod tests {
    use super::{Crc8, Crc16, Crc32, Md5};

    #[test]
    fn public_checksum_api_updates_without_trait_import() {
        let input = b"123456789";
        let (head, tail) = input.split_at(4);

        let mut crc8 = Crc8::new();
        crc8.update(head);
        crc8.update(tail);
        assert_eq!(crc8.value(), 0xF4);

        let mut crc16 = Crc16::flac();
        crc16.update(head);
        crc16.update(tail);
        assert_eq!(crc16.value(), 0xFEE8);

        let mut crc32 = Crc32::ieee();
        crc32.update(head);
        crc32.update(tail);
        assert_eq!(crc32.value(), 0xCBF4_3926);

        let mut md5 = Md5::new();
        md5.update(b"message ");
        md5.update(b"digest");
        assert_eq!(
            md5.finalize(),
            [
                0xF9, 0x6B, 0x69, 0x7D, 0x7C, 0xB7, 0x93, 0x8D, 0x52, 0x5A, 0x2F, 0x31, 0xAA, 0xF1,
                0x61, 0xD0,
            ]
        );
    }
}
