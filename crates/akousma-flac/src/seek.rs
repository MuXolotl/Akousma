//! Bounded sync search used by initial packetization and fallback seeking.

use std::io::{Read, Seek, SeekFrom};

use akousma_core::checksum::Crc16;
use akousma_core::{Error, ErrorKind};

use crate::frame::{self, FrameHeader, MAX_HEADER_LEN};
use crate::streaminfo::StreamInfo;

const SCAN_STEP: usize = 8 * 1024;
/// A fallback seek examines at most one MiB after each binary-search probe.
pub(crate) const MAX_SEEK_SCAN_BYTES: u64 = 1024 * 1024;
/// Initial sync recovery is bounded, while still allowing a large prefix of
/// non-audio data to be skipped.
pub(crate) const MAX_INITIAL_SYNC_BYTES: u64 = 16 * 1024 * 1024;

/// Finds the first valid full frame header in `[start, end)`, checking CRC-8.
pub(crate) fn find_header<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    max_scan: u64,
    sample_rate: Option<u32>,
    bits_per_sample: Option<u8>,
) -> Result<Option<(u64, FrameHeader)>, Error> {
    if start >= end || max_scan == 0 {
        return Ok(None);
    }
    let scan_end = end.min(start.saturating_add(max_scan));
    let mut base = start;
    let mut buffer = [0u8; SCAN_STEP + MAX_HEADER_LEN];
    while base < scan_end {
        reader.seek(SeekFrom::Start(base)).map_err(io_error)?;
        let available = usize::try_from(scan_end - base)
            .unwrap_or(usize::MAX)
            .min(SCAN_STEP + MAX_HEADER_LEN);
        let mut filled = 0usize;
        while filled < available {
            let count = reader
                .read(&mut buffer[filled..available])
                .map_err(io_error)?;
            if count == 0 {
                break;
            }
            filled += count;
        }
        let step = if scan_end - base <= SCAN_STEP as u64 {
            filled
        } else {
            SCAN_STEP.min(filled)
        };
        let candidates = step.min(filled.saturating_sub(1));
        let mut offset = 0;
        while let Some(sync) = frame::next_sync_byte(&buffer[..filled], offset) {
            if sync >= candidates {
                break;
            }
            if frame::has_sync(&buffer[sync..filled])
                && let Ok(header) =
                    frame::parse_header(&buffer[sync..filled], sample_rate, bits_per_sample, true)
            {
                return Ok(Some((base + sync as u64, header)));
            }
            offset = sync + 1;
        }
        if filled == 0 || filled < SCAN_STEP && scan_end - base > SCAN_STEP as u64 {
            break;
        }
        base = base.saturating_add(SCAN_STEP as u64);
    }
    Ok(None)
}

/// Finds a candidate header whose frame boundary is confirmed by its CRC-16
/// or by the next frame's sample number. A valid header CRC-8 alone can occur
/// inside compressed audio and is not enough for a random-access seek.
pub(crate) fn find_valid_header<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    max_scan: u64,
    streaminfo: &StreamInfo,
    max_frame_bytes: usize,
) -> Result<Option<(u64, FrameHeader)>, Error> {
    let scan_end = end.min(start.saturating_add(max_scan));
    let mut next = start;
    while next < scan_end {
        let Some(candidate) = find_header(
            reader,
            next,
            scan_end,
            scan_end - next,
            Some(streaminfo.sample_rate),
            Some(streaminfo.bits_per_sample),
        )?
        else {
            return Ok(None);
        };
        if valid_frame_candidate(
            reader,
            candidate.0,
            candidate.1,
            end,
            streaminfo,
            max_frame_bytes,
        )? {
            return Ok(Some(candidate));
        }
        next = candidate.0.saturating_add(1);
    }
    Ok(None)
}

/// Checks a possible frame start by walking to a candidate next header and
/// checking the preceding frame CRC-16. A CRC-bad frame is still a real frame
/// when its next sample number is continuous; the decoder will report its CRC.
fn valid_frame_candidate<R: Read + Seek>(
    reader: &mut R,
    position: u64,
    header: FrameHeader,
    end: u64,
    streaminfo: &StreamInfo,
    max_frame_bytes: usize,
) -> Result<bool, Error> {
    let fixed_block_size = u32::from(streaminfo.max_block_size);
    let expected_sample = header
        .first_sample(fixed_block_size)?
        .checked_add(u64::from(header.block_size))
        .ok_or(ErrorKind::InvalidData)?;
    let minimum_end = position
        .saturating_add(header.header_len as u64)
        .saturating_add(2);
    if minimum_end > end {
        return Ok(false);
    }
    let frame_limit = u64::try_from(max_frame_bytes).unwrap_or(u64::MAX);
    let frame_end = end.min(position.saturating_add(frame_limit));
    if minimum_end > frame_end {
        return Ok(false);
    }

    let mut frame_crc = Crc16::flac();
    let mut crc_position = position;
    let mut next = minimum_end;
    while next.saturating_add(1) < frame_end {
        let Some((next_position, next_header)) = find_header(
            reader,
            next,
            frame_end,
            frame_end - next,
            Some(streaminfo.sample_rate),
            Some(streaminfo.bits_per_sample),
        )?
        else {
            break;
        };
        let protected_end = next_position.saturating_sub(2);
        if protected_end < crc_position {
            next = next_position.saturating_add(1);
            continue;
        }
        // A continuous sample number already confirms the frame boundary, so
        // the whole-frame CRC-16 is only read when the numbers do not line up.
        let next_sample = next_header.first_sample(fixed_block_size)?;
        if next_sample == expected_sample {
            return Ok(true);
        }
        update_crc(reader, &mut frame_crc, crc_position, protected_end)?;
        crc_position = protected_end;
        if frame_crc.value() == read_crc(reader, protected_end)? {
            return Ok(true);
        }
        next = next_position.saturating_add(1);
    }

    // STREAMINFO identifies a final frame even when its CRC is corrupt. Keep
    // it seekable so that the decoder, rather than the demuxer, reports that
    // corruption when the caller reads it.
    if frame_end == end {
        let protected_end = end.saturating_sub(2);
        if protected_end >= crc_position {
            // The total sample count identifies the final frame even when its
            // CRC is corrupt, keeping it seekable for the decoder to report.
            if streaminfo.total_samples == expected_sample {
                return Ok(true);
            }
            update_crc(reader, &mut frame_crc, crc_position, protected_end)?;
            if frame_crc.value() == read_crc(reader, protected_end)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn update_crc<R: Read + Seek>(
    reader: &mut R,
    crc: &mut Crc16,
    start: u64,
    end: u64,
) -> Result<(), Error> {
    reader.seek(SeekFrom::Start(start)).map_err(io_error)?;
    let mut remaining = end.saturating_sub(start);
    let mut buffer = [0u8; SCAN_STEP];
    while remaining != 0 {
        let size = usize::try_from(remaining)
            .unwrap_or(buffer.len())
            .min(buffer.len());
        let count = reader.read(&mut buffer[..size]).map_err(io_error)?;
        if count == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        crc.update(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(())
}

fn read_crc<R: Read + Seek>(reader: &mut R, position: u64) -> Result<u16, Error> {
    reader.seek(SeekFrom::Start(position)).map_err(io_error)?;
    let mut bytes = [0u8; 2];
    reader.read_exact(&mut bytes).map_err(io_error)?;
    Ok(u16::from_be_bytes(bytes))
}

/// A bounded binary search by the frame's coded sample number. The nearest
/// frame at or before `target` is returned when one was found.
///
/// Every probe reads the first valid frame header at or after the probe
/// position. The probe is the midpoint of `[low, high)`, with one
/// refinement: sample numbers grow monotonically with frame position, so
/// the straight line through the two most recent probed frames follows the
/// local bytes-per-sample slope and crosses `target` within a frame or two
/// of the answer on real streams. The first refinement uses the declared
/// stream density when STREAMINFO carries a total sample count. The
/// estimate is used only strictly inside `[low, high)`; every other case
/// falls back to the midpoint. An estimate that stops moving the bracket
/// switches the search to plain bisection, which sweeps the bracket from
/// below onto the answer frame. The worst case is therefore the bisection
/// search this refinement starts from, bounded by the same probe cap.
pub(crate) fn binary_search<R: Read + Seek>(
    reader: &mut R,
    first_pos: u64,
    end: u64,
    target: u64,
    streaminfo: &StreamInfo,
    first_header: FrameHeader,
    max_frame_bytes: usize,
) -> Result<Option<(u64, FrameHeader)>, Error> {
    let mut best = (first_pos, first_header);
    // The two most recent probed frames, as (position, sample number).
    let mut last: Option<(u64, u64)> = None;
    let mut prev: Option<(u64, u64)> = None;
    // Set once the interpolation estimate stops moving the bracket.
    let mut bisect = false;
    let mut low = first_pos;
    let mut high = end;
    for _ in 0..32 {
        if high.saturating_sub(low) <= 1 {
            break;
        }
        let middle = low + (high - low) / 2;
        let second = prev
            .or_else(|| (streaminfo.total_samples != 0).then_some((end, streaminfo.total_samples)));
        let probe = if bisect {
            middle
        } else {
            match (last, second) {
                (Some((lp, ls)), Some((sp, ss))) if ss != ls => {
                    let d_pos = i128::from(lp) - i128::from(sp);
                    let d_sam = i128::from(ls) - i128::from(ss);
                    let d_tgt = i128::from(target) - i128::from(ls);
                    d_tgt
                        .checked_mul(d_pos)
                        .and_then(|scaled| i128::from(lp).checked_add(scaled / d_sam))
                        .filter(|&estimated| {
                            estimated > i128::from(low) && estimated < i128::from(high)
                        })
                        .and_then(|estimated| u64::try_from(estimated).ok())
                        .unwrap_or(middle)
                }
                _ => middle,
            }
        };
        let Some(candidate) = find_valid_header(
            reader,
            probe,
            end,
            MAX_SEEK_SCAN_BYTES,
            streaminfo,
            max_frame_bytes,
        )?
        else {
            high = middle;
            continue;
        };
        let sample = candidate
            .1
            .first_sample(u32::from(streaminfo.max_block_size))?;
        prev = last;
        last = Some((candidate.0, sample));
        if sample <= target {
            if candidate.0 >= best.0 {
                best = candidate;
            }
            low = candidate.0.saturating_add(1);
        } else {
            let before = high;
            high = candidate.0;
            if high == before {
                if bisect {
                    // A bisection probe that lands on the frame at the upper
                    // edge repeats forever: no later probe can move the
                    // bracket, so the search is done.
                    break;
                }
                // The estimate keeps landing on the same frame past the
                // target: the secant slope is biased here. Plain bisection
                // probes the middle of the shrinking bracket instead.
                bisect = true;
            }
        }
    }
    Ok(Some(best))
}

fn io_error(error: std::io::Error) -> Error {
    let kind = ErrorKind::from(error.kind());
    Error::from(kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn simple_header(number: u64) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xF9, 0x19, 0x18];
        bytes.push(number as u8);
        let mut crc = akousma_core::Crc8::new();
        crc.update(&bytes);
        bytes.push(crc.value());
        bytes
    }

    fn variable_header(sample: u64) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xF9, 0x19, 0x18];
        if sample < 0x80 {
            bytes.push(sample as u8);
        } else {
            bytes.extend_from_slice(&[0xC0 | (sample >> 6) as u8, 0x80 | (sample as u8 & 0x3F)]);
        }
        let mut crc = akousma_core::Crc8::new();
        crc.update(&bytes);
        bytes.push(crc.value());
        bytes
    }

    fn frame(header: Vec<u8>, payload: &[u8]) -> Vec<u8> {
        let mut bytes = header;
        bytes.extend_from_slice(payload);
        let mut crc = Crc16::flac();
        crc.update(&bytes);
        bytes.extend_from_slice(&crc.value().to_be_bytes());
        bytes
    }

    #[test]
    fn bounded_sync_search_checks_complete_header_crc() {
        let good = simple_header(0);
        let mut bytes = vec![0x12; 64];
        bytes.extend_from_slice(&good);
        let mut cursor = Cursor::new(bytes);
        let found = find_header(&mut cursor, 0, 70, 70, None, None).unwrap();
        assert_eq!(found.unwrap().0, 64);

        let mut false_sync = vec![0xFF, 0xF9, 0x19, 0x18, 0, 1];
        false_sync.extend_from_slice(&good);
        let mut cursor = Cursor::new(false_sync);
        assert_eq!(
            find_header(&mut cursor, 0, 12, 12, None, None)
                .unwrap()
                .unwrap()
                .0,
            6
        );

        let mut boundary = vec![0x12; SCAN_STEP - 1];
        boundary.extend_from_slice(&good);
        let end = boundary.len() as u64;
        let mut cursor = Cursor::new(boundary);
        assert_eq!(
            find_header(&mut cursor, 0, end, end, None, None)
                .unwrap()
                .unwrap()
                .0,
            (SCAN_STEP - 1) as u64
        );
    }

    #[test]
    fn seek_search_rejects_a_valid_header_crc_inside_audio() {
        let fake = variable_header(7);
        let mut payload = vec![0x12; 8];
        let fake_position = variable_header(0).len() as u64 + payload.len() as u64;
        payload.extend_from_slice(&fake);
        payload.extend_from_slice(&[0x34; 8]);
        let first = frame(variable_header(0), &payload);
        let second_position = first.len() as u64;
        let second = frame(variable_header(192), &[0x56; 8]);
        let third = frame(variable_header(384), &[0x78; 8]);
        let mut bytes = first;
        bytes.extend_from_slice(&second);
        bytes.extend_from_slice(&third);

        let info = StreamInfo::from_frame(8_000, 1, 8, 192).unwrap();
        let mut cursor = Cursor::new(bytes);
        let end = cursor.get_ref().len() as u64;
        let found = find_valid_header(
            &mut cursor,
            fake_position,
            end,
            MAX_SEEK_SCAN_BYTES,
            &info,
            1 << 20,
        )
        .unwrap()
        .unwrap();
        assert_eq!(found.0, second_position);
        assert_eq!(found.1.first_sample(192).unwrap(), 192);
    }

    #[test]
    fn interpolation_search_lands_on_the_last_frame_at_or_before_target() {
        // Variable-blocking frames at sample numbers 0, 100, ..., 1900 with
        // varying payload sizes: the bytes-per-sample density is not
        // uniform, which is what the interpolation probe has to survive.
        // The streaminfo built from the first frame carries no total sample
        // count, so the search runs without the stream-density anchor.
        let mut frames = Vec::new();
        let mut samples = Vec::new();
        for (index, sample) in (0..20u64).map(|index| index * 100).enumerate() {
            let payload = vec![0x12u8; 8 + (index * 7) % 64];
            samples.push(sample);
            frames.push(frame(variable_header(sample), &payload));
        }
        let bytes: Vec<u8> = frames.concat();
        let end = bytes.len() as u64;
        let info = StreamInfo::from_frame(8_000, 1, 8, 64).unwrap();
        assert_eq!(info.total_samples, 0);
        let header = frame::parse_header(&bytes, Some(8_000), Some(8), true).unwrap();
        assert_eq!(header.first_sample(64).unwrap(), 0);

        // Frame starts, in order, for the position check.
        let starts: Vec<u64> = {
            let mut offset = 0u64;
            frames
                .iter()
                .map(|frame| {
                    let start = offset;
                    offset += frame.len() as u64;
                    start
                })
                .collect()
        };

        for target in [0, 1, 50, 100, 149, 950, 1899, 1900, 1901, 5000] {
            let mut cursor = Cursor::new(bytes.clone());
            let found = binary_search(&mut cursor, 0, end, target, &info, header, 1 << 20)
                .unwrap()
                .unwrap();
            let sample = found.1.first_sample(64).unwrap();
            let expected = *samples.iter().rev().find(|&&s| s <= target).unwrap();
            assert_eq!(sample, expected, "target {target}");
            assert_eq!(
                found.0,
                starts[samples.iter().position(|&s| s == expected).unwrap()]
            );
        }
    }
}
