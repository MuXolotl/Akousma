use std::io::Cursor;

use akousma_core::audio::{AudioBuf, AudioPlanes};
use akousma_core::codec::{Decoder, Packet};
use akousma_core::probe::Demuxer;
use akousma_core::units::{SeekMode, SeekTarget};
use akousma_core::{DecodeOptions, DemuxOptions, ErrorKind};
use akousma_flac::{FlacDecoder, FlacDemuxer};

use crate::common::{
    BitWriter, constant_frame, frame_with_payload, native_stream, seektable, streaminfo,
};

fn seekable_file(with_index: bool) -> (Vec<u8>, Vec<Vec<u8>>) {
    let frames = [1i64, 2, 3]
        .into_iter()
        .enumerate()
        .map(|(index, sample)| constant_frame((index * 16) as u64, 8_000, 8, 0, &[sample], 16))
        .collect::<Vec<_>>();
    let extras = if with_index {
        let offsets = [
            0,
            frames[0].len() as u64,
            (frames[0].len() + frames[1].len()) as u64,
        ];
        let payload = seektable(&[
            (0, offsets[0], 16),
            (16, offsets[1], 16),
            (32, offsets[2], 16),
        ]);
        vec![(3u8, payload)]
    } else {
        Vec::new()
    };
    let info = streaminfo(8_000, 1, 8, 16, 16, 48, [0; 16]);
    (native_stream(&info, &extras, &frames), frames)
}

#[test]
fn accurate_and_coarse_seek_land_on_the_indexed_frame() {
    let (bytes, _) = seekable_file(true);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();

    let sought = demuxer
        .seek(
            SeekMode::Accurate,
            SeekTarget::Frame {
                track_id: 0,
                frame: 20,
            },
        )
        .unwrap();
    assert_eq!((sought.required_ts, sought.actual_ts), (20, 16));
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!((packet.pts, packet.trim_start, packet.trim_end), (16, 4, 0));

    let track = demuxer.tracks()[0].clone();
    let mut decoder = FlacDecoder::new(&track.params, &DecodeOptions::new()).unwrap();
    let mut output = AudioBuf::new(
        AudioPlanes::I32(vec![Vec::new()]),
        track.params.sample_rate,
        track.params.channel_mask,
        track.params.bits_per_sample,
    )
    .unwrap();
    decoder.decode(&packet, &mut output).unwrap();
    assert_eq!(output.frames(), 12);
    assert_eq!(output.plane::<i32>(0).unwrap(), &[2 << 24; 12]);

    let sought = demuxer
        .seek(
            SeekMode::Coarse,
            SeekTarget::Frame {
                track_id: 0,
                frame: 20,
            },
        )
        .unwrap();
    assert_eq!((sought.required_ts, sought.actual_ts), (20, 16));
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!((packet.pts, packet.trim_start), (16, 0));
}

#[test]
fn fallback_binary_search_works_without_a_seektable() {
    let (bytes, _) = seekable_file(false);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let sought = demuxer
        .seek(
            SeekMode::Accurate,
            SeekTarget::Frame {
                track_id: 0,
                frame: 35,
            },
        )
        .unwrap();
    assert_eq!((sought.required_ts, sought.actual_ts), (35, 32));
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!((packet.pts, packet.trim_start), (32, 3));
}

#[test]
fn accurate_seek_walks_forward_from_a_sparse_seektable_point() {
    let (_, frames) = seekable_file(false);
    let info = streaminfo(8_000, 1, 8, 16, 16, 48, [0; 16]);
    let sparse_index = seektable(&[(0, 0, 16)]);
    let bytes = native_stream(&info, &[(3, sparse_index)], &frames);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let sought = demuxer
        .seek(
            SeekMode::Accurate,
            SeekTarget::Frame {
                track_id: 0,
                frame: 35,
            },
        )
        .unwrap();
    assert_eq!((sought.required_ts, sought.actual_ts), (35, 32));
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!((packet.pts, packet.trim_start), (32, 3));
}

#[test]
fn failed_track_seek_leaves_the_packet_cursor_unchanged() {
    let (bytes, frames) = seekable_file(true);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let error = demuxer
        .seek(
            SeekMode::Accurate,
            SeekTarget::Frame {
                track_id: 1,
                frame: 16,
            },
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::TrackNotFound);
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, frames[0]);
}

#[test]
fn fixed_blocking_uses_streaminfo_nominal_block_size_for_timestamps() {
    let mut payload = BitWriter::default();
    payload.write_bit(false);
    payload.write_bits(0, 6); // CONSTANT
    payload.write_bit(false);
    payload.write_signed(3, 8);
    let first = frame_with_payload(0, false, 8_000, 8, 0, 16, &payload.finish());
    let mut payload = BitWriter::default();
    payload.write_bit(false);
    payload.write_bits(0, 6); // CONSTANT
    payload.write_bit(false);
    payload.write_signed(6, 8);
    let second = frame_with_payload(1, false, 8_000, 8, 0, 16, &payload.finish());
    let info = streaminfo(8_000, 1, 8, 16, 16, 6, [0; 16]);
    let bytes = native_stream(&info, &[], &[first, second]);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.pts, 0);
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.pts, 16);
}

#[test]
fn seeking_to_known_end_clears_pending_frames() {
    let (bytes, _) = seekable_file(true);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let result = demuxer
        .seek(
            SeekMode::Accurate,
            SeekTarget::Frame {
                track_id: 0,
                frame: 100,
            },
        )
        .unwrap();
    assert_eq!((result.required_ts, result.actual_ts), (48, 48));
    assert!(!demuxer.next_packet(&mut Packet::default()).unwrap());
}

#[test]
fn interpolation_search_survives_mixed_block_sizes() {
    // One hundred frames with block sizes 16 and 4096: the bytes-per-sample
    // density jumps by two orders of magnitude, so the interpolation
    // estimate is biased over most of the stream and the search has to fall
    // back to bisection without ever missing the frame that holds the
    // target. Sample numbers pass through the one-, two-, three- and
    // four-byte forms of the variable-length header number, and the
    // declared total sample count is both present and absent.
    let mut frames = Vec::new();
    let mut starts = Vec::new();
    let mut next = 0u64;
    for index in 0..100u64 {
        let block = if index >= 16 && (index - 16) % 4 == 3 {
            4096
        } else {
            16
        };
        frames.push(constant_frame(next, 8_000, 8, 0, &[index as i64], block));
        starts.push(next);
        next += block as u64;
    }
    let total = next;
    // The starts must pass through the two-byte and four-byte forms of the
    // variable-length header number.
    assert!(starts.iter().any(|&start| (0x80..0x800).contains(&start)));
    assert!(starts.last().is_some_and(|&start| start >= 0x1_0000));
    for known in [true, false] {
        let declared = if known { total } else { 0 };
        let info = streaminfo(8_000, 1, 8, 16, 4096, declared, [0; 16]);
        let bytes = native_stream(&info, &[], &frames);
        let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
        let mut packet = Packet::default();
        for (index, &start) in starts.iter().enumerate() {
            let block = if index >= 16 && (index - 16) % 4 == 3 {
                4096u64
            } else {
                16u64
            };
            for target in [start, start + block / 2, start + block - 1] {
                let sought = demuxer
                    .seek(
                        SeekMode::Accurate,
                        SeekTarget::Frame {
                            track_id: 0,
                            frame: target,
                        },
                    )
                    .unwrap();
                assert_eq!(
                    (sought.required_ts, sought.actual_ts),
                    (target, start),
                    "known={known} target={target}"
                );
                assert!(demuxer.next_packet(&mut packet).unwrap());
                assert_eq!(packet.pts, start);
            }
        }
    }
}
