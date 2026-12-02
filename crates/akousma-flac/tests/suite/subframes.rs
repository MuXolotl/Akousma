use akousma_core::audio::{AudioBuf, AudioPlanes};
use akousma_core::channel::ChannelMask;
use akousma_core::codec::{Decoder, Packet};
use akousma_core::{DecodeOptions, Error, ErrorKind};
use akousma_flac::{FlacDecoder, StreamInfo};

use crate::common::{BitWriter, constant_frame, frame_with_payload, streaminfo};

fn mask(channels: u8) -> ChannelMask {
    match channels {
        1 => ChannelMask::MONO,
        2 => ChannelMask::STEREO,
        3 => ChannelMask::from_raw(0x0007),
        4 => ChannelMask::from_raw(0x0033),
        5 => ChannelMask::from_raw(0x0037),
        6 => ChannelMask::from_raw(0x003F),
        7 => ChannelMask::from_raw(0x070F),
        8 => ChannelMask::from_raw(0x063F),
        _ => ChannelMask::EMPTY,
    }
}

fn decode(frame: Vec<u8>, channels: u8, bits: u8) -> Result<AudioBuf, Error> {
    let info = streaminfo(8_000, channels, bits, 16, 16, 16, [0; 16]);
    let params = StreamInfo::parse(&info)?.codec_params(mask(channels));
    let mut decoder = FlacDecoder::new(&params, &DecodeOptions::new())?;
    let mut output = AudioBuf::new(
        AudioPlanes::I32(vec![Vec::new(); usize::from(channels)]),
        8_000,
        mask(channels),
        bits,
    )?;
    let packet = Packet {
        pts: 0,
        duration: 16,
        data: frame,
        ..Packet::default()
    };
    decoder.decode(&packet, &mut output)?;
    Ok(output)
}

fn right_aligned(output: &AudioBuf, channel: usize) -> Vec<i32> {
    let shift = u32::from(32 - output.bits_per_sample());
    output
        .plane::<i32>(channel)
        .unwrap()
        .iter()
        .map(|sample| *sample >> shift)
        .collect()
}

fn begin_subframe(bits: &mut BitWriter, kind: u8, wasted: bool) {
    bits.write_bit(false);
    bits.write_bits(u64::from(kind), 6);
    bits.write_bit(wasted);
}

fn begin_fixed_residual(bits: &mut BitWriter, order: usize, warmups: &[i64], residuals: &[i32]) {
    begin_subframe(bits, 8 + order as u8, false);
    for &sample in warmups {
        bits.write_signed(sample, 8);
    }
    bits.write_bits(0, 2); // partitioned Rice with four-bit parameters
    bits.write_bits(0, 4); // one partition
    bits.write_bits(0, 4); // Rice parameter zero
    for &residual in residuals {
        bits.write_rice(residual, 0);
    }
}

#[test]
fn constant_subframes_cover_standard_integer_widths() {
    for (bits, sample) in [(8, -7), (16, -1234), (24, -123_456), (32, -123_456_789)] {
        let frame = constant_frame(0, 8_000, bits, 0, &[sample], 16);
        let output = decode(frame, 1, bits).unwrap();
        assert_eq!(right_aligned(&output, 0), vec![sample as i32; 16]);
    }
}

#[test]
fn verbatim_subframe_preserves_each_signed_sample() {
    let values: Vec<i64> = (0..16).map(|index| index - 8).collect();
    let mut payload = BitWriter::default();
    begin_subframe(&mut payload, 1, false);
    for &sample in &values {
        payload.write_signed(sample, 8);
    }
    let frame = frame_with_payload(0, true, 8_000, 8, 0, 16, &payload.finish());
    let output = decode(frame, 1, 8).unwrap();
    assert_eq!(
        right_aligned(&output, 0),
        values.iter().map(|&x| x as i32).collect::<Vec<_>>()
    );
}

#[test]
fn fixed_predictors_orders_zero_and_four_decode_rice_residuals() {
    let values = [1, -1, 2, -2, 3, -3, 0, 1, 0, -1, 2, 0, -2, 3, 0, -3];
    let mut order0 = BitWriter::default();
    begin_fixed_residual(&mut order0, 0, &[], &values);
    let frame = frame_with_payload(0, true, 8_000, 8, 0, 16, &order0.finish());
    assert_eq!(
        right_aligned(&decode(frame, 1, 8).unwrap(), 0),
        values.to_vec()
    );

    let mut order4 = BitWriter::default();
    begin_fixed_residual(&mut order4, 4, &[1, 2, 3, 4], &[0; 12]);
    let frame = frame_with_payload(0, true, 8_000, 8, 0, 16, &order4.finish());
    assert_eq!(
        right_aligned(&decode(frame, 1, 8).unwrap(), 0),
        (1..=16).collect::<Vec<i32>>()
    );
}

#[test]
fn lpc_subframe_reconstructs_warmups_coefficients_and_residuals() {
    let mut payload = BitWriter::default();
    begin_subframe(&mut payload, 33, false); // LPC order 2
    payload.write_signed(1, 16);
    payload.write_signed(1, 16);
    payload.write_bits(1, 4); // coefficient precision = 2 bits
    payload.write_signed(0, 5); // shift
    payload.write_signed(1, 2);
    payload.write_signed(1, 2);
    payload.write_bits(0, 2); // Rice method 0
    payload.write_bits(0, 4); // partition order 0
    payload.write_bits(0, 4); // Rice parameter 0
    for _ in 0..14 {
        payload.write_rice(0, 0);
    }
    let frame = frame_with_payload(0, true, 8_000, 16, 0, 16, &payload.finish());
    assert_eq!(
        right_aligned(&decode(frame, 1, 16).unwrap(), 0),
        [
            1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987
        ]
    );
}

#[test]
fn wasted_bits_are_restored_before_msb_aligned_output() {
    let mut payload = BitWriter::default();
    begin_subframe(&mut payload, 0, true);
    payload.write_bits(0b01, 2); // one zero followed by the unary terminator
    payload.write_signed(5, 6); // 5 << 2 = 20
    let frame = frame_with_payload(0, true, 8_000, 8, 0, 16, &payload.finish());
    assert_eq!(
        right_aligned(&decode(frame, 1, 8).unwrap(), 0),
        vec![20; 16]
    );
}

#[test]
fn left_side_right_side_and_mid_side_restore_stereo_channels() {
    let left_side = constant_frame(0, 8_000, 8, 8, &[10, 4], 16);
    let left = decode(left_side, 2, 8).unwrap();
    assert_eq!(right_aligned(&left, 0), vec![10; 16]);
    assert_eq!(right_aligned(&left, 1), vec![6; 16]);

    let side_right = constant_frame(0, 8_000, 8, 9, &[4, 6], 16);
    let right = decode(side_right, 2, 8).unwrap();
    assert_eq!(right_aligned(&right, 0), vec![10; 16]);
    assert_eq!(right_aligned(&right, 1), vec![6; 16]);

    let mid_side = constant_frame(0, 8_000, 8, 10, &[4, 3], 16);
    let stereo = decode(mid_side, 2, 8).unwrap();
    assert_eq!(right_aligned(&stereo, 0), vec![6; 16]);
    assert_eq!(right_aligned(&stereo, 1), vec![3; 16]);
}

#[test]
fn reconstructed_channel_out_of_range_is_rejected() {
    // Both subframes fit their coded widths, but left - side exceeds the
    // 8-bit channel range after decorrelation.
    let frame = constant_frame(0, 8_000, 8, 8, &[100, -100], 16);
    let error = decode(frame, 2, 8).unwrap_err();
    assert_eq!(error.kind, ErrorKind::CorruptFrame);
}

#[test]
fn thirty_two_bit_mid_side_uses_a_33_bit_side_subframe() {
    let frame = constant_frame(0, 8_000, 32, 10, &[-1, (1i64 << 32) - 1], 16);
    let output = decode(frame, 2, 32).unwrap();
    assert_eq!(right_aligned(&output, 0), vec![i32::MAX; 16]);
    assert_eq!(right_aligned(&output, 1), vec![i32::MIN; 16]);
}
