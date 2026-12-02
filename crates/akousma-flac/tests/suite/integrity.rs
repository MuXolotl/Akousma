use akousma_core::audio::{AudioBuf, AudioPlanes};
use akousma_core::checksum::IntegrityStatus;
use akousma_core::codec::{DecodeEnd, Decoder, Packet};
use akousma_core::{ChecksumKind, DecodeOptions, ErrorKind, ErrorReason};
use akousma_flac::{FlacDecoder, StreamInfo};

use crate::common::{constant_frame, md5_pcm, streaminfo};

fn decoder(bits: u8, total: u64, digest: [u8; 16], verify: bool) -> FlacDecoder {
    let body = streaminfo(8_000, 1, bits, 16, 16, total, digest);
    let params = StreamInfo::parse(&body)
        .unwrap()
        .codec_params(akousma_core::ChannelMask::MONO);
    FlacDecoder::new(&params, &DecodeOptions::new().with_verify_checksums(verify)).unwrap()
}

fn decode(
    decoder: &mut FlacDecoder,
    frame: Vec<u8>,
    pts: u64,
) -> Result<AudioBuf, akousma_core::Error> {
    decode_trimmed(decoder, frame, pts, 0, 0)
}

fn decode_trimmed(
    decoder: &mut FlacDecoder,
    frame: Vec<u8>,
    pts: u64,
    trim_start: u32,
    trim_end: u32,
) -> Result<AudioBuf, akousma_core::Error> {
    let mut output = AudioBuf::new(
        AudioPlanes::I32(vec![Vec::new()]),
        8_000,
        akousma_core::ChannelMask::MONO,
        decoder.params().bits_per_sample,
    )?;
    let packet = Packet {
        pts,
        duration: 16,
        trim_start,
        trim_end,
        data: frame,
        ..Packet::default()
    };
    decoder.decode(&packet, &mut output)?;
    Ok(output)
}

#[test]
fn md5_verifies_the_untrimmed_pcm_stream() {
    let pcm = vec![-7; 16];
    let digest = md5_pcm(&pcm, 8);
    let frame = constant_frame(0, 8_000, 8, 0, &[-7], 16);
    let mut decoder = decoder(8, 16, digest, true);
    let output = decode_trimmed(&mut decoder, frame, 0, 2, 3).unwrap();
    assert_eq!(output.frames(), 11);
    assert_eq!(
        decoder.finalize(DecodeEnd::EndOfStream).unwrap(),
        IntegrityStatus::VerifiedOk
    );
}

#[test]
fn md5_mismatch_has_a_typed_reason() {
    let frame = constant_frame(0, 8_000, 8, 0, &[1], 16);
    let mut decoder = decoder(8, 16, [0xA5; 16], true);
    decode(&mut decoder, frame, 0).unwrap();
    let error = decoder.finalize(DecodeEnd::EndOfStream).unwrap_err();
    assert_eq!(error.kind, ErrorKind::ChecksumMismatch);
    assert_eq!(
        error.reason,
        Some(ErrorReason::Checksum(ChecksumKind::StreamMd5))
    );
}

#[test]
fn frame_header_and_frame_crc_failures_are_distinguished() {
    let good = constant_frame(0, 8_000, 8, 0, &[1], 16);
    let mut bad_header = good.clone();
    let header_len = crate::common::frame_header(0, true, 8_000, 8, 0, 16).len();
    bad_header[header_len - 1] ^= 1;
    let mut header_decoder = decoder(8, 16, [0; 16], true);
    let error = decode(&mut header_decoder, bad_header, 0).unwrap_err();
    assert_eq!(error.kind, ErrorKind::ChecksumMismatch);
    assert_eq!(
        error.reason,
        Some(ErrorReason::Checksum(ChecksumKind::FrameHeaderCrc8))
    );

    let mut bad_frame_crc = good;
    let last = bad_frame_crc.len() - 1;
    bad_frame_crc[last] ^= 1;
    let mut frame_decoder = decoder(8, 16, [0; 16], true);
    let error = decode(&mut frame_decoder, bad_frame_crc, 0).unwrap_err();
    assert_eq!(error.kind, ErrorKind::ChecksumMismatch);
    assert_eq!(
        error.reason,
        Some(ErrorReason::Checksum(ChecksumKind::FrameCrc16))
    );
}

#[test]
fn verified_packet_skips_frame_crc16_but_not_header_crc8() {
    let good = constant_frame(0, 8_000, 8, 0, &[1], 16);
    let mut bad_crc = good.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 1;
    let mut output = AudioBuf::new(
        AudioPlanes::I32(vec![Vec::new()]),
        8_000,
        akousma_core::ChannelMask::MONO,
        8,
    )
    .unwrap();
    let packet = Packet {
        pts: 0,
        duration: 16,
        data: bad_crc,
        checksum_verified: true,
        ..Packet::default()
    };
    let mut verified = decoder(8, 16, [0; 16], true);
    verified.decode(&packet, &mut output).unwrap();

    let header_len = crate::common::frame_header(0, true, 8_000, 8, 0, 16).len();
    let mut bad_header = good;
    bad_header[header_len - 1] ^= 1;
    let packet = Packet {
        pts: 0,
        duration: 16,
        data: bad_header,
        checksum_verified: true,
        ..Packet::default()
    };
    let mut header_decoder = decoder(8, 16, [0; 16], true);
    let error = header_decoder.decode(&packet, &mut output).unwrap_err();
    assert_eq!(error.kind, ErrorKind::ChecksumMismatch);
    assert_eq!(
        error.reason,
        Some(ErrorReason::Checksum(ChecksumKind::FrameHeaderCrc8))
    );
}

#[test]
fn not_present_and_disabled_md5_have_distinct_statuses() {
    let frame = constant_frame(0, 8_000, 8, 0, &[1], 16);
    let mut absent = decoder(8, 16, [0; 16], true);
    decode(&mut absent, frame.clone(), 0).unwrap();
    assert_eq!(
        absent.finalize(DecodeEnd::EndOfStream).unwrap(),
        IntegrityStatus::NotPresent
    );

    let mut disabled = decoder(8, 16, [0xA5; 16], false);
    decode(&mut disabled, frame, 0).unwrap();
    assert_eq!(
        disabled.finalize(DecodeEnd::EndOfStream).unwrap(),
        IntegrityStatus::NotChecked
    );
}

#[test]
fn incomplete_start_after_zero_and_sequence_gaps_are_not_verified() {
    let frame0 = constant_frame(0, 8_000, 8, 0, &[1], 16);
    let digest = md5_pcm(&[1; 16], 8);
    let mut incomplete = decoder(8, 16, digest, true);
    decode(&mut incomplete, frame0.clone(), 0).unwrap();
    assert_eq!(
        incomplete.finalize(DecodeEnd::Incomplete).unwrap(),
        IntegrityStatus::NotChecked
    );

    let mut after_start = decoder(8, 32, [0xA5; 16], true);
    let later = constant_frame(16, 8_000, 8, 0, &[1], 16);
    decode(&mut after_start, later, 16).unwrap();
    assert_eq!(
        after_start.finalize(DecodeEnd::EndOfStream).unwrap(),
        IntegrityStatus::NotChecked
    );

    let mut gap = decoder(8, 32, [0xA5; 16], true);
    decode(&mut gap, frame0, 0).unwrap();
    let frame16 = constant_frame(16, 8_000, 8, 0, &[1], 16);
    let packet = Packet {
        pts: 32,
        duration: 16,
        data: frame16,
        ..Packet::default()
    };
    let mut output = AudioBuf::new(
        AudioPlanes::I32(vec![Vec::new()]),
        8_000,
        akousma_core::ChannelMask::MONO,
        8,
    )
    .unwrap();
    gap.decode(&packet, &mut output).unwrap();
    assert_eq!(
        gap.finalize(DecodeEnd::EndOfStream).unwrap(),
        IntegrityStatus::NotChecked
    );
}

#[test]
fn unknown_total_does_not_prevent_a_complete_md5_check() {
    let digest = md5_pcm(&[-3; 16], 8);
    let frame = constant_frame(0, 8_000, 8, 0, &[-3], 16);
    let mut decoder = decoder(8, 0, digest, true);
    decode(&mut decoder, frame, 0).unwrap();
    assert_eq!(
        decoder.finalize(DecodeEnd::EndOfStream).unwrap(),
        IntegrityStatus::VerifiedOk
    );
}

#[test]
fn md5_packs_non_byte_aligned_signed_samples() {
    for bits in [8, 12, 15, 16, 20, 24, 32] {
        let sample = (1i32 << (bits - 2)) - 37;
        let pcm = vec![sample; 16];
        let digest = md5_pcm(&pcm, bits);
        let frame = constant_frame(0, 8_000, bits, 0, &[i64::from(sample)], 16);
        let mut decoder = decoder(bits, 16, digest, true);
        decode(&mut decoder, frame, 0).unwrap();
        assert_eq!(
            decoder.finalize(DecodeEnd::EndOfStream).unwrap(),
            IntegrityStatus::VerifiedOk,
            "{bits}-bit PCM"
        );
    }
}
