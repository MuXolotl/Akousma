//! FLAC frame headers, including the coded sample/frame number and header CRC.

use akousma_core::checksum::Crc8;
use akousma_core::{ChecksumKind, Error, ErrorKind, ErrorReason};

/// Largest header length permitted by the coded number and uncommon fields.
pub(crate) const MAX_HEADER_LEN: usize = 16;

/// Parsed frame header. The coded number is a sample number for variable
/// blocking and a frame number for fixed blocking.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameHeader {
    pub block_size: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    pub channel_assignment: u8,
    pub variable_blocking: bool,
    pub coded_number: u64,
    pub header_len: usize,
}

impl FrameHeader {
    /// First sample represented by this frame.
    pub fn first_sample(self, fixed_block_size: u32) -> Result<u64, Error> {
        if self.variable_blocking {
            Ok(self.coded_number)
        } else {
            self.coded_number
                .checked_mul(u64::from(fixed_block_size))
                .ok_or_else(|| Error::from(ErrorKind::InvalidData))
        }
    }
}

/// True for the fixed 15-bit sync and blocking-strategy bit of RFC 9639.
#[inline]
pub(crate) fn has_sync(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] & 0xFE == 0xF8
}

/// Returns the next index `i >= from` where a sync could start: `bytes[i]` is
/// `0xFF` and a following byte exists. Words without any `0xFF` byte are
/// skipped eight bytes at a time, which jumps over compressed payloads that
/// rarely contain `0xFF`. The caller still checks the second sync byte.
#[inline]
pub(crate) fn next_sync_byte(bytes: &[u8], from: usize) -> Option<usize> {
    // The final byte cannot start a sync because it has no successor.
    let end = bytes.len().saturating_sub(1);
    let (words, _) = bytes.get(from..end)?.as_chunks::<8>();
    for (w, word) in words.iter().enumerate() {
        let inverted = u64::from_be_bytes(*word) ^ 0xFFFF_FFFF_FFFF_FFFF;
        // A zero byte in `inverted` is a `0xFF` byte in the word.
        let zero = inverted.wrapping_sub(0x0101_0101_0101_0101) & !inverted & 0x8080_8080_8080_8080;
        if zero != 0 {
            let base = from + w * 8;
            for (k, &byte) in word.iter().enumerate() {
                if byte == 0xFF {
                    return Some(base + k);
                }
            }
        }
    }
    let tail = from + words.len() * 8;
    (tail..end).find(|&i| bytes[i] == 0xFF)
}

/// Parses and validates a complete FLAC frame header.
///
/// `sample_rate_hint` and `bits_hint` are STREAMINFO values used when the
/// corresponding frame-header field is zero. Pass `check_crc = false` only
/// when the caller explicitly disabled checksum verification; the header's
/// structural fields are still checked.
pub(crate) fn parse_header(
    bytes: &[u8],
    sample_rate_hint: Option<u32>,
    bits_hint: Option<u8>,
    check_crc: bool,
) -> Result<FrameHeader, Error> {
    if bytes.len() < 4 {
        return Err(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64));
    }
    if !has_sync(bytes) {
        return Err(Error::at(ErrorKind::InvalidHeader, 0));
    }
    let strategy = bytes[1] & 1 != 0;
    let block_rate = bytes[2];
    let channel_bits = bytes[3];
    if channel_bits & 1 != 0 {
        return Err(Error::at(ErrorKind::InvalidHeader, 3));
    }
    let block_code = block_rate >> 4;
    let rate_code = block_rate & 0x0F;
    let block_size = match block_code {
        0 => return Err(Error::at(ErrorKind::InvalidHeader, 2)),
        1 => 192,
        2..=5 => 144u32 << block_code,
        6 | 7 => 0,
        _ => 1u32 << block_code,
    };
    if block_code < 6 && !(1..=65_535).contains(&block_size) {
        return Err(Error::at(ErrorKind::InvalidHeader, 2));
    }

    let sample_rate_code = match rate_code {
        0 => sample_rate_hint.ok_or(Error::at(ErrorKind::InvalidHeader, 2))?,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12..=14 => 0,
        _ => return Err(Error::at(ErrorKind::InvalidHeader, 2)),
    };

    let channel_assignment = channel_bits >> 4;
    let channels = match channel_assignment {
        0..=7 => channel_assignment + 1,
        8..=10 => 2,
        _ => return Err(Error::at(ErrorKind::InvalidHeader, 3)),
    };
    let sample_size_code = (channel_bits >> 1) & 0x07;
    let bits_per_sample = match sample_size_code {
        0 => bits_hint.ok_or(Error::at(ErrorKind::InvalidHeader, 3))?,
        1 => 8,
        2 => 12,
        3 => return Err(Error::at(ErrorKind::InvalidHeader, 3)),
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => unreachable!(),
    };
    if !(4..=32).contains(&bits_per_sample) {
        return Err(Error::at(ErrorKind::InvalidHeader, 3));
    }
    let (coded_number, number_len) = parse_coded_number(bytes, 4, strategy)?;
    let mut pos = 4 + number_len;
    let block_size = match block_code {
        6 => {
            let value = *bytes
                .get(pos)
                .ok_or(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64))?;
            pos += 1;
            u32::from(value) + 1
        }
        7 => {
            let pair = bytes
                .get(pos..pos + 2)
                .ok_or(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64))?;
            pos += 2;
            u32::from(u16::from_be_bytes([pair[0], pair[1]])) + 1
        }
        _ => block_size,
    };
    let sample_rate = match rate_code {
        12 => {
            let value = u32::from(
                *bytes
                    .get(pos)
                    .ok_or(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64))?,
            );
            pos += 1;
            value * 1000
        }
        13 | 14 => {
            let pair = bytes
                .get(pos..pos + 2)
                .ok_or(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64))?;
            pos += 2;
            let value = u32::from(u16::from_be_bytes([pair[0], pair[1]]));
            if rate_code == 13 { value } else { value * 10 }
        }
        _ => sample_rate_code,
    };
    if sample_rate == 0 || !(1..=65_535).contains(&block_size) {
        return Err(Error::at(ErrorKind::InvalidHeader, 2));
    }
    let stored_crc = *bytes
        .get(pos)
        .ok_or(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64))?;
    if check_crc {
        let mut crc = Crc8::new();
        crc.update(&bytes[..pos]);
        if crc.value() != stored_crc {
            return Err(Error::at_with_reason(
                ErrorKind::ChecksumMismatch,
                ErrorReason::Checksum(ChecksumKind::FrameHeaderCrc8),
                pos as u64,
            ));
        }
    }
    Ok(FrameHeader {
        block_size,
        sample_rate,
        channels,
        bits_per_sample,
        channel_assignment,
        variable_blocking: strategy,
        coded_number,
        header_len: pos + 1,
    })
}

fn parse_coded_number(bytes: &[u8], at: usize, variable: bool) -> Result<(u64, usize), Error> {
    let first = *bytes
        .get(at)
        .ok_or(Error::at(ErrorKind::UnexpectedEof, at as u64))?;
    let (len, initial, min_value) = match first {
        0x00..=0x7F => (1usize, u64::from(first), 0),
        0xC0..=0xDF => (2, u64::from(first & 0x1F), 0x80),
        0xE0..=0xEF => (3, u64::from(first & 0x0F), 0x800),
        0xF0..=0xF7 => (4, u64::from(first & 0x07), 0x1_0000),
        0xF8..=0xFB => (5, u64::from(first & 0x03), 0x20_0000),
        0xFC..=0xFD => (6, u64::from(first & 0x01), 0x400_0000),
        0xFE => (7, 0, 0x8000_0000),
        _ => return Err(Error::at(ErrorKind::InvalidHeader, at as u64)),
    };
    let tail = bytes
        .get(at + 1..at + len)
        .ok_or(Error::at(ErrorKind::UnexpectedEof, bytes.len() as u64))?;
    let mut value = initial;
    for (index, &byte) in tail.iter().enumerate() {
        if byte & 0xC0 != 0x80 {
            return Err(Error::at(ErrorKind::InvalidHeader, (at + index + 1) as u64));
        }
        value = (value << 6) | u64::from(byte & 0x3F);
    }
    let max = if variable {
        (1u64 << 36) - 1
    } else {
        (1u64 << 31) - 1
    };
    if value < min_value || value > max {
        return Err(Error::at(ErrorKind::InvalidHeader, at as u64));
    }
    Ok((value, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(
        number: u64,
        variable: bool,
        block_code: u8,
        rate_code: u8,
        channel: u8,
        bps: u8,
    ) -> Vec<u8> {
        let mut bytes = vec![
            0xFF,
            0xF8 | u8::from(variable),
            (block_code << 4) | rate_code,
            (channel << 4) | (bps << 1),
        ];
        let encoded = encode_number(number);
        bytes.extend_from_slice(&encoded);
        if block_code == 6 {
            bytes.push(191);
        } else if block_code == 7 {
            bytes.extend_from_slice(&191u16.to_be_bytes());
        }
        if matches!(rate_code, 12) {
            bytes.push(44);
        } else if matches!(rate_code, 13 | 14) {
            bytes.extend_from_slice(&44_100u16.to_be_bytes());
        }
        let mut crc = Crc8::new();
        crc.update(&bytes);
        bytes.push(crc.value());
        bytes
    }

    fn encode_number(value: u64) -> Vec<u8> {
        if value < 0x80 {
            return vec![value as u8];
        }
        let minima = [0x80, 0x800, 0x1_0000, 0x20_0000, 0x400_0000, 0x8000_0000];
        let len = minima
            .iter()
            .position(|&minimum| value < minimum)
            .map_or(7, |index| index + 1);
        if len == 7 {
            let mut out = vec![0xFE];
            for shift in (0..6).rev() {
                out.push(0x80 | ((value >> (shift * 6)) as u8 & 0x3F));
            }
            return out;
        }
        let head_bits = 7 - len;
        let prefix = ((0xFFu16 << (8 - len)) & 0xFF) as u8;
        let mut out = vec![prefix | ((value >> (6 * (len - 1))) as u8 & ((1 << head_bits) - 1))];
        for shift in (0..len - 1).rev() {
            out.push(0x80 | ((value >> (shift * 6)) as u8 & 0x3F));
        }
        out
    }

    #[test]
    fn parses_header_tables_and_sample_number() {
        let bytes = header(0x1_2345, true, 6, 9, 1, 4);
        let parsed = parse_header(&bytes, None, None, true).unwrap();
        assert_eq!(parsed.block_size, 192);
        assert_eq!(parsed.sample_rate, 44_100);
        assert_eq!(parsed.channels, 2);
        assert_eq!(parsed.bits_per_sample, 16);
        assert_eq!(parsed.first_sample(192).unwrap(), 0x1_2345);
    }

    #[test]
    fn fixed_frame_number_uses_stream_block_size() {
        let bytes = header(3, false, 6, 4, 0, 1);
        let parsed = parse_header(&bytes, None, None, true).unwrap();
        assert_eq!(parsed.block_size, 192);
        assert_eq!(parsed.first_sample(4096).unwrap(), 12_288);
    }

    #[test]
    fn next_sync_byte_matches_a_naive_scan() {
        // A naive reference: the next 0xFF that still has a following byte.
        fn naive(bytes: &[u8], from: usize) -> Option<usize> {
            (from..bytes.len().saturating_sub(1)).find(|&i| bytes[i] == 0xFF)
        }
        let mut data = vec![0x12u8; 40];
        data[7] = 0xFF;
        data[8] = 0xFF;
        data[15] = 0xFF;
        data[31] = 0xFF;
        data[39] = 0xFF; // last byte: no successor, never a sync start
        for from in 0..=data.len() + 2 {
            let mut expect = naive(&data, from);
            let mut got = next_sync_byte(&data, from);
            assert_eq!(got, expect, "first sync from {from}");
            // Walk every subsequent sync the same way the scan loop does.
            while let Some(position) = got {
                expect = naive(&data, position + 1);
                got = next_sync_byte(&data, position + 1);
                assert_eq!(got, expect, "sync after {position}");
            }
        }
        // All-0xFF and empty inputs exercise the word filter and the tail.
        let dense = vec![0xFFu8; 33];
        for from in 0..=dense.len() {
            assert_eq!(next_sync_byte(&dense, from), naive(&dense, from));
        }
        assert_eq!(next_sync_byte(&[], 0), None);
        assert_eq!(next_sync_byte(&[0xFF], 0), None);
        assert_eq!(next_sync_byte(&[0xFF, 0xF8], 0), Some(0));
    }

    #[test]
    fn header_crc_reserved_and_number_canonicality() {
        let mut bytes = header(7, true, 1, 4, 0, 1);
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert_eq!(
            parse_header(&bytes, None, None, true).unwrap_err().reason,
            Some(ErrorReason::Checksum(ChecksumKind::FrameHeaderCrc8))
        );
        assert!(parse_header(&bytes, None, None, false).is_ok());
        let mut reserved = header(7, true, 1, 4, 0, 1);
        reserved[3] |= 1;
        assert_eq!(
            parse_header(&reserved, None, None, false).unwrap_err().kind,
            ErrorKind::InvalidHeader
        );
        let mut noncanonical = header(0x80, true, 1, 4, 0, 1);
        noncanonical.splice(4..5, [0xC0, 0x80]);
        let mut crc = Crc8::new();
        crc.update(&noncanonical[..noncanonical.len() - 1]);
        *noncanonical.last_mut().unwrap() = crc.value();
        assert_eq!(
            parse_header(&noncanonical, None, None, true)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidHeader
        );
    }
}
