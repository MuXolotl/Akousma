//! STREAMINFO parsing and the codec parameters shared by native FLAC and
//! packet-based FLAC streams.

use akousma_core::channel::ChannelMask;
use akousma_core::codec::{CodecId, CodecParams};
use akousma_core::{Error, ErrorKind};

/// The 34-byte FLAC STREAMINFO payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    /// Smallest encoded block size, or zero when a writer leaves it unknown.
    pub min_block_size: u16,
    /// Largest encoded block size.
    pub max_block_size: u16,
    /// Smallest encoded frame size, or zero when unknown.
    pub min_frame_size: u32,
    /// Largest encoded frame size, or zero when unknown.
    pub max_frame_size: u32,
    /// Sample rate in hertz.
    pub sample_rate: u32,
    /// Number of channels, `1..=8`.
    pub channels: u8,
    /// Significant bits per decoded sample, `4..=32`.
    pub bits_per_sample: u8,
    /// Number of inter-channel sample frames, or zero when unknown.
    pub total_samples: u64,
    /// STREAMINFO MD5, all zero when no digest was supplied.
    pub md5: [u8; 16],
    body: [u8; 34],
}

impl StreamInfo {
    /// Parses the body of STREAMINFO, exactly 34 bytes.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidData`] if `bytes` are not exactly 34 bytes or one
    /// of the fixed-width fields is invalid.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let body: [u8; 34] = bytes
            .try_into()
            .map_err(|_| Error::at(ErrorKind::InvalidData, 0))?;
        let min_block_size = u16::from_be_bytes([body[0], body[1]]);
        let max_block_size = u16::from_be_bytes([body[2], body[3]]);
        let min_frame_size = u24(&body[4..7]);
        let max_frame_size = u24(&body[7..10]);
        let packed = u64::from_be_bytes(
            body[10..18]
                .try_into()
                .map_err(|_| ErrorKind::InvalidData)?,
        );
        let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
        let channels = (((packed >> 41) & 0x7) as u8) + 1;
        let bits_per_sample = (((packed >> 36) & 0x1F) as u8) + 1;
        let total_samples = packed & 0xF_FFFF_FFFF;
        let mut md5 = [0; 16];
        md5.copy_from_slice(&body[18..34]);

        // Some widely used encoders store zero for the minimum block size.
        // It is treated as an unknown lower bound, while all non-zero values
        // and the maximum still obey the format's block-size range.
        let min_valid = min_block_size == 0 || min_block_size >= 16;
        let frames_valid =
            min_frame_size == 0 || max_frame_size == 0 || min_frame_size <= max_frame_size;
        if !min_valid
            || max_block_size < 16
            || min_block_size > max_block_size
            || !frames_valid
            || sample_rate == 0
            || !(4..=32).contains(&bits_per_sample)
            || !(1..=8).contains(&channels)
        {
            return Err(Error::at(ErrorKind::InvalidData, 0));
        }
        Ok(Self {
            min_block_size,
            max_block_size,
            min_frame_size,
            max_frame_size,
            sample_rate,
            channels,
            bits_per_sample,
            total_samples,
            md5,
            body,
        })
    }

    /// The exact 34 STREAMINFO bytes, suitable for `CodecParams::extra_data`.
    #[must_use]
    pub const fn body(&self) -> &[u8; 34] {
        &self.body
    }

    /// Returns `true` if STREAMINFO contains a non-zero MD5 digest.
    #[must_use]
    pub fn has_md5(&self) -> bool {
        self.md5.iter().any(|&byte| byte != 0)
    }

    /// Builds a codec parameter block from STREAMINFO.
    #[must_use]
    pub fn codec_params(&self, channel_mask: ChannelMask) -> CodecParams {
        CodecParams {
            codec: CodecId::Flac,
            sample_rate: self.sample_rate,
            channels: self.channels,
            channel_mask: channel_mask.fit(self.channels),
            bits_per_sample: self.bits_per_sample,
            block_align: 0,
            delay: 0,
            padding: 0,
            total_frames: (self.total_samples != 0).then_some(self.total_samples),
            extra_data: self.body.to_vec(),
        }
    }

    /// Constructs a minimal STREAMINFO body for a stream that starts at a
    /// frame header and has no metadata marker.
    pub(crate) fn from_frame(
        sample_rate: u32,
        channels: u8,
        bits_per_sample: u8,
        block_size: u32,
    ) -> Result<Self, Error> {
        if sample_rate == 0
            || sample_rate > 0xF_FFFF
            || !(1..=8).contains(&channels)
            || !(4..=32).contains(&bits_per_sample)
            || !(1..=65_535).contains(&block_size)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        // Without STREAMINFO, use the first frame as the decoder's bound.
        // The minimum stays at the format's ordinary 16-sample threshold so
        // a short first frame can still be the stream's only/final frame.
        let min_block = 16u16;
        let max_block = (block_size as u16).max(min_block);
        let mut body = [0u8; 34];
        body[0..2].copy_from_slice(&min_block.to_be_bytes());
        body[2..4].copy_from_slice(&max_block.to_be_bytes());
        let packed = (u64::from(sample_rate) << 44)
            | (u64::from(channels - 1) << 41)
            | (u64::from(bits_per_sample - 1) << 36);
        body[10..18].copy_from_slice(&packed.to_be_bytes());
        Self::parse(&body)
    }
}

fn u24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streaminfo(rate: u32, channels: u8, bits: u8, total: u64) -> [u8; 34] {
        let mut body = [0u8; 34];
        body[0..2].copy_from_slice(&16u16.to_be_bytes());
        body[2..4].copy_from_slice(&4096u16.to_be_bytes());
        let packed = (u64::from(rate) << 44)
            | (u64::from(channels - 1) << 41)
            | (u64::from(bits - 1) << 36)
            | total;
        body[10..18].copy_from_slice(&packed.to_be_bytes());
        body
    }

    #[test]
    fn streaminfo_exact_fields_and_extra_data() {
        let body = streaminfo(48_000, 2, 24, 12_345);
        let info = StreamInfo::parse(&body).unwrap();
        assert_eq!(
            (info.sample_rate, info.channels, info.bits_per_sample),
            (48_000, 2, 24)
        );
        assert_eq!(info.total_samples, 12_345);
        assert_eq!(info.codec_params(ChannelMask::STEREO).extra_data, body);
        assert_eq!(
            info.codec_params(ChannelMask::STEREO).total_frames,
            Some(12_345)
        );
        assert_eq!(
            StreamInfo::parse(&body[..33]).unwrap_err().kind,
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn streaminfo_ranges_and_unknowns() {
        let mut body = streaminfo(44_100, 1, 16, 0);
        assert_eq!(StreamInfo::parse(&body).unwrap().total_samples, 0);
        body[0..2].copy_from_slice(&0u16.to_be_bytes());
        assert_eq!(StreamInfo::parse(&body).unwrap().min_block_size, 0);
        body[0..2].copy_from_slice(&15u16.to_be_bytes());
        assert_eq!(
            StreamInfo::parse(&body).unwrap_err().kind,
            ErrorKind::InvalidData
        );
        body = streaminfo(0, 1, 16, 0);
        assert_eq!(
            StreamInfo::parse(&body).unwrap_err().kind,
            ErrorKind::InvalidData
        );
    }
}
