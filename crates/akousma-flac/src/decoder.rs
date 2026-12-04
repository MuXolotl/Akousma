//! Packet-based FLAC frame decoder and STREAMINFO integrity lifecycle.

use akousma_core::audio::{AudioBuf, AudioPlanes};
use akousma_core::checksum::{Crc16, IntegrityStatus, Md5};
use akousma_core::codec::{CodecId, CodecParams, DecodeEnd, Decoder, Packet};
use akousma_core::io::BitReaderMsb;
use akousma_core::{ChecksumKind, DecodeOptions, Error, ErrorKind, ErrorReason};

use crate::channel;
use crate::frame::{self, FrameHeader};
use crate::streaminfo::StreamInfo;
use crate::subframe::decode_subframe;

/// Decoder of one complete FLAC frame per [`Packet`]. It can also be reused by
/// packet-based containers because it does not read or depend on a container.
#[derive(Debug)]
pub struct FlacDecoder {
    params: CodecParams,
    max_block_size: usize,
    verify_checksums: bool,
    apply_trim: bool,
    expected_md5: [u8; 16],
    has_md5: bool,
    md5: Md5,
    continuous: bool,
    next_sample: Option<u64>,
    saw_packet: bool,
    channels: Vec<Vec<i64>>,
    channel_mask: akousma_core::ChannelMask,
}

impl FlacDecoder {
    /// Creates a frame decoder from the track's parameters.
    ///
    /// `CodecParams::extra_data` must be exactly the 34-byte STREAMINFO body.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::UnsupportedCodec`] for a different codec,
    /// [`ErrorKind::UnsupportedFeature`] if `extra_data` is not the 34-byte
    /// body, [`ErrorKind::InvalidData`] for inconsistent parameters, and
    /// [`ErrorKind::LimitExceeded`] if its reusable frame buffers cannot be
    /// reserved.
    pub fn new(params: &CodecParams, options: &DecodeOptions) -> Result<Self, Error> {
        if params.codec != CodecId::Flac {
            return Err(ErrorKind::UnsupportedCodec.into());
        }
        if params.extra_data.len() != 34 {
            // In particular, WAVE_FORMAT_FLAC packets are block fragments
            // rather than complete FLAC frames; no packetizer is provided.
            return Err(ErrorKind::UnsupportedFeature.into());
        }
        let info = StreamInfo::parse(&params.extra_data)?;
        if params.sample_rate != info.sample_rate
            || params.channels != info.channels
            || params.bits_per_sample != info.bits_per_sample
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let max_block_size = usize::from(info.max_block_size);
        let mut channels = Vec::new();
        channels
            .try_reserve_exact(usize::from(info.channels))
            .map_err(|_| ErrorKind::LimitExceeded)?;
        for _ in 0..info.channels {
            let mut plane = Vec::new();
            plane
                .try_reserve_exact(max_block_size)
                .map_err(|_| ErrorKind::LimitExceeded)?;
            channels.push(plane);
        }
        let mask = params.channel_mask.fit(info.channels);
        Ok(Self {
            params: params.clone(),
            max_block_size,
            verify_checksums: options.verify_checksums,
            apply_trim: options.apply_trim,
            expected_md5: info.md5,
            has_md5: info.has_md5(),
            md5: Md5::new(),
            continuous: true,
            next_sample: Some(0),
            saw_packet: false,
            channels,
            channel_mask: mask,
        })
    }

    /// Creates a boxed decoder for a [`CodecRegistry`](akousma_core::CodecRegistry).
    ///
    /// # Errors
    ///
    /// Same as [`FlacDecoder::new`].
    pub fn boxed(params: &CodecParams, options: &DecodeOptions) -> Result<Box<dyn Decoder>, Error> {
        Ok(Box::new(Self::new(params, options)?))
    }

    /// Decodes one frame into reusable right-aligned channel work buffers.
    fn decode_frame(&mut self, packet: &Packet) -> Result<FrameHeader, Error> {
        if packet.data.len() < 8 {
            return Err(ErrorKind::CorruptFrame.into());
        }
        let header = frame::parse_header(
            &packet.data,
            Some(self.params.sample_rate),
            Some(self.params.bits_per_sample),
            self.verify_checksums,
        )
        .map_err(|err| match err.reason {
            Some(ErrorReason::Checksum(ChecksumKind::FrameHeaderCrc8)) => err,
            _ => Error::from(ErrorKind::CorruptFrame),
        })?;
        if header.channels != self.params.channels
            || header.sample_rate != self.params.sample_rate
            || header.bits_per_sample != self.params.bits_per_sample
        {
            return Err(ErrorKind::ResetRequired.into());
        }
        let block_size = usize::try_from(header.block_size).map_err(|_| ErrorKind::CorruptFrame)?;
        if block_size > self.max_block_size
            || packet.duration != 0 && packet.duration != header.block_size
        {
            return Err(ErrorKind::CorruptFrame.into());
        }
        let footer = packet
            .data
            .len()
            .checked_sub(2)
            .filter(|&footer| footer >= header.header_len)
            .ok_or(ErrorKind::CorruptFrame)?;
        // A frame checksum already verified by the demuxer is not recomputed.
        if self.verify_checksums && !packet.checksum_verified {
            let mut crc = Crc16::flac();
            crc.update(&packet.data[..footer]);
            let stored = u16::from_be_bytes([packet.data[footer], packet.data[footer + 1]]);
            if crc.value() != stored {
                return Err(Error::at_with_reason(
                    ErrorKind::ChecksumMismatch,
                    ErrorReason::Checksum(ChecksumKind::FrameCrc16),
                    footer as u64,
                ));
            }
        }
        let payload = &packet.data[header.header_len..footer];
        let mut bits = BitReaderMsb::new(payload);
        for (index, samples) in self.channels.iter_mut().enumerate() {
            samples.clear();
            samples.resize(block_size, 0);
            let side_channel = match header.channel_assignment {
                8 => index == 1,
                9 => index == 0,
                10 => index == 1,
                _ => false,
            };
            let width = self
                .params
                .bits_per_sample
                .checked_add(u8::from(side_channel))
                .ok_or(ErrorKind::CorruptFrame)?;
            decode_subframe(&mut bits, block_size, width, samples)
                .map_err(|_| Error::from(ErrorKind::CorruptFrame))?;
        }
        let padding = ((8 - (bits.bit_position() & 7)) & 7) as u32;
        if bits.read_bits(padding)? != 0 || bits.bit_position() != payload.len() as u64 * 8 {
            return Err(ErrorKind::CorruptFrame.into());
        }
        channel::reconstruct(&mut self.channels, header.channel_assignment)?;
        Ok(header)
    }

    fn prepare_output(&self, out: &mut AudioBuf) -> Result<(), Error> {
        let matches = out.plane::<i32>(0).is_some()
            && out.channels() == self.params.channels
            && out.sample_rate() == self.params.sample_rate
            && out.channel_mask() == self.channel_mask
            && out.bits_per_sample() == self.params.bits_per_sample;
        if !matches {
            let mut planes = Vec::new();
            planes
                .try_reserve_exact(usize::from(self.params.channels))
                .map_err(|_| ErrorKind::LimitExceeded)?;
            planes.resize_with(usize::from(self.params.channels), Vec::new);
            *out = AudioBuf::new(
                AudioPlanes::I32(planes),
                self.params.sample_rate,
                self.channel_mask,
                self.params.bits_per_sample,
            )?;
        }
        Ok(())
    }

    fn update_md5(&mut self, packet: &Packet, block_size: u32) -> Result<(), Error> {
        let first = packet.pts;
        let end = first
            .checked_add(u64::from(block_size))
            .ok_or(ErrorKind::CorruptFrame)?;
        if self.continuous && self.next_sample == Some(first) {
            if self.verify_checksums && self.has_md5 {
                let total = block_size as usize;
                match usize::from(self.params.bits_per_sample).div_ceil(8) {
                    1 => md5_planar::<1>(&mut self.md5, &self.channels, total),
                    2 => md5_planar::<2>(&mut self.md5, &self.channels, total),
                    3 => md5_planar::<3>(&mut self.md5, &self.channels, total),
                    _ => md5_planar::<4>(&mut self.md5, &self.channels, total),
                }
            }
            self.next_sample = Some(end);
        } else {
            self.continuous = false;
            self.next_sample = None;
        }
        self.saw_packet = true;
        Ok(())
    }
}

/// Bytes packed per MD5 update, matching the core PCM staging: a multiple of
/// the 64-byte MD5 block, large enough to amortize the update call.
const MD5_STAGING_BYTES: usize = 960;

/// Packs planar samples straight into little-endian MD5 bytes, interleaving by
/// frame, without an intermediate interleaved sample buffer.
///
/// The output pass has already range-checked every sample against the stream
/// bit depth (at most 32), so each value fits `i32` and the casts are lossless.
fn md5_planar<const W: usize>(md5: &mut Md5, planes: &[Vec<i64>], block_size: usize) {
    let channels = planes.len();
    let group_frames = MD5_STAGING_BYTES / (W * channels);
    let mut staging = [0u8; MD5_STAGING_BYTES];
    let mut frame_index = 0;
    while frame_index < block_size {
        let count = group_frames.min(block_size - frame_index);
        let used = count * channels * W;
        {
            let (slots, _) = staging.as_chunks_mut::<W>();
            let used_slots = &mut slots[..count * channels];
            match planes {
                [mono] => {
                    let samples = &mono[frame_index..frame_index + count];
                    for (slot, &sample) in used_slots.iter_mut().zip(samples) {
                        slot.copy_from_slice(&(sample as i32).to_le_bytes()[..W]);
                    }
                }
                [left, right] => {
                    let mask = (1u64 << (W * 8)) - 1;
                    let samples = left[frame_index..frame_index + count]
                        .iter()
                        .zip(&right[frame_index..frame_index + count]);
                    for (pair, (&l, &r)) in
                        used_slots.as_chunks_mut::<2>().0.iter_mut().zip(samples)
                    {
                        // Both channels share one little-endian word: the low
                        // W bytes hold the left sample, the next W the right.
                        let word = ((l as i32 as u64) & mask) | ((r as i32 as u64) << (W * 8));
                        pair.as_flattened_mut()
                            .copy_from_slice(&word.to_le_bytes()[..2 * W]);
                    }
                }
                _ => {
                    let mut slot_index = 0;
                    for frame in frame_index..frame_index + count {
                        for plane in planes {
                            let sample = plane[frame] as i32;
                            used_slots[slot_index].copy_from_slice(&sample.to_le_bytes()[..W]);
                            slot_index += 1;
                        }
                    }
                }
            }
        }
        md5.update(&staging[..used]);
        frame_index += count;
    }
}

impl Decoder for FlacDecoder {
    fn params(&self) -> &CodecParams {
        &self.params
    }

    /// Decodes one complete FLAC frame.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::CorruptFrame`] for malformed subframes or frame
    /// structure, [`ErrorKind::ChecksumMismatch`] with a typed reason for a
    /// bad header CRC-8 or frame CRC-16, and [`ErrorKind::ResetRequired`] if
    /// frame parameters change mid-stream.
    fn decode(&mut self, packet: &Packet, out: &mut AudioBuf) -> Result<(), Error> {
        let header = self.decode_frame(packet)?;
        let first_sample = header.first_sample(
            u32::try_from(self.max_block_size).map_err(|_| ErrorKind::InvalidData)?,
        )?;
        if packet.pts != first_sample {
            // Container timestamps are sample-domain and must identify the
            // same FLAC frame described by the codec header.
            self.continuous = false;
            self.next_sample = None;
        }
        self.prepare_output(out)?;
        out.reset_window(header.block_size as usize)?;
        let bits = u32::from(self.params.bits_per_sample);
        let shift = 32 - bits;
        let limit = 1i64 << (bits - 1);
        for (channel_index, source) in self.channels.iter().enumerate() {
            let destination = out
                .plane_mut::<i32>(channel_index)
                .ok_or(ErrorKind::InvalidData)?;
            // from is in [-limit, limit) exactly when from + limit, read as
            // unsigned, has no bit at or above `bits` (no overflow). The bits
            // of every sample are collected without a branch so that the loop
            // vectorizes; one out-of-range sample rejects the whole frame.
            let mut outside = 0u64;
            for (to, &from) in destination.iter_mut().zip(source) {
                outside |= from.wrapping_add(limit) as u64;
                *to = (from as i32) << shift;
            }
            if outside >> bits != 0 {
                return Err(ErrorKind::CorruptFrame.into());
            }
        }
        if self.apply_trim {
            out.apply_trim(packet.trim_start, packet.trim_end);
        }
        self.update_md5(packet, header.block_size)?;
        Ok(())
    }

    fn reset(&mut self) {
        self.continuous = false;
        self.next_sample = None;
        self.saw_packet = false;
    }

    fn finalize(&mut self, end: DecodeEnd) -> Result<IntegrityStatus, Error> {
        if !self.has_md5 {
            return Ok(IntegrityStatus::NotPresent);
        }
        if !self.verify_checksums {
            return Ok(IntegrityStatus::NotChecked);
        }
        let total_matches = self
            .params
            .total_frames
            .is_none_or(|total| self.next_sample == Some(total));
        if end != DecodeEnd::EndOfStream || !self.continuous || !self.saw_packet || !total_matches {
            return Ok(IntegrityStatus::NotChecked);
        }
        if self.md5.clone().finalize() != self.expected_md5 {
            return Err(Error::with_reason(
                ErrorKind::ChecksumMismatch,
                ErrorReason::Checksum(ChecksumKind::StreamMd5),
            ));
        }
        Ok(IntegrityStatus::VerifiedOk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference digest: interleave into `i32` and use the core PCM packer.
    fn reference_md5(planes: &[Vec<i64>], bps: u8) -> [u8; 16] {
        let block_size = planes[0].len();
        let mut interleaved = Vec::new();
        for frame in 0..block_size {
            for plane in planes {
                interleaved.push(plane[frame] as i32);
            }
        }
        let mut md5 = Md5::new();
        md5.update_pcm(&interleaved, u32::from(bps)).unwrap();
        md5.finalize()
    }

    fn planar_md5(planes: &[Vec<i64>], bps: u8) -> [u8; 16] {
        let block_size = planes[0].len();
        let mut md5 = Md5::new();
        match usize::from(bps).div_ceil(8) {
            1 => md5_planar::<1>(&mut md5, planes, block_size),
            2 => md5_planar::<2>(&mut md5, planes, block_size),
            3 => md5_planar::<3>(&mut md5, planes, block_size),
            _ => md5_planar::<4>(&mut md5, planes, block_size),
        }
        md5.finalize()
    }

    #[test]
    fn md5_planar_matches_reference_across_widths_and_layouts() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state
        };
        for bps in [4u8, 8, 12, 16, 20, 24, 32] {
            let limit = 1i64 << (bps - 1);
            for channels in 1..=8usize {
                for block_size in [1usize, 2, 7, 240, 241, 4096] {
                    let planes: Vec<Vec<i64>> = (0..channels)
                        .map(|_| {
                            (0..block_size)
                                .map(|_| (next() % (2 * limit as u64)) as i64 - limit)
                                .collect()
                        })
                        .collect();
                    assert_eq!(
                        planar_md5(&planes, bps),
                        reference_md5(&planes, bps),
                        "bps={bps} channels={channels} block_size={block_size}"
                    );
                }
            }
        }
    }
}
