use std::io::Cursor;

use akousma_core::probe::Demuxer;
use akousma_core::{DemuxOptions, ErrorKind, FormatLimits, Packet};
use akousma_flac::FlacDemuxer;

use crate::common::{constant_frame, frame_header, frame_with_payload, native_stream, streaminfo};

#[test]
fn emits_one_whole_frame_per_packet_with_sample_domain_timestamps() {
    let first = constant_frame(0, 8_000, 8, 0, &[17], 16);
    let second = constant_frame(16, 8_000, 8, 0, &[-9], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 32, [0; 16]);
    let bytes = native_stream(&info, &[], &[first.clone(), second.clone()]);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let mut packet = Packet::default();

    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!((packet.pts, packet.duration), (0, 16));
    assert_eq!(packet.data, first);
    assert!(packet.checksum_verified);
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!((packet.pts, packet.duration), (16, 16));
    assert_eq!(packet.data, second);
    assert!(!packet.checksum_verified);
    assert!(!demuxer.next_packet(&mut packet).unwrap());
    assert!(packet.data.is_empty());
    assert!(!packet.checksum_verified);
}

#[test]
fn frame_boundary_ignores_a_valid_header_inside_frame_payload() {
    // This embedded header has a valid CRC-8 but does not continue the current
    // sample sequence. It must not split the packet.
    let false_header = frame_header(99, true, 8_000, 8, 0, 16);
    let mut payload = vec![0x13, 0x37];
    payload.extend_from_slice(&false_header);
    let first = frame_with_payload(0, true, 8_000, 8, 0, 16, &payload);
    let second = constant_frame(16, 8_000, 8, 0, &[7], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 32, [0; 16]);
    let bytes = native_stream(&info, &[], &[first.clone(), second.clone()]);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let mut packet = Packet::default();

    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, first);
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, second);
    assert!(!demuxer.next_packet(&mut packet).unwrap());
}

#[test]
fn sequential_header_keeps_boundary_when_previous_frame_crc_is_bad() {
    let mut first = constant_frame(0, 8_000, 8, 0, &[3], 16);
    let last = first.len() - 1;
    first[last] ^= 1;
    let second = constant_frame(16, 8_000, 8, 0, &[4], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 32, [0; 16]);
    let bytes = native_stream(&info, &[], &[first.clone(), second.clone()]);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let mut packet = Packet::default();

    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, first);
    assert!(!packet.checksum_verified);
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, second);
    assert!(!packet.checksum_verified);
    assert!(!demuxer.next_packet(&mut packet).unwrap());
}

#[test]
fn sync_recovery_uses_complete_header_crc_and_is_bounded() {
    let frame = constant_frame(0, 8_000, 8, 0, &[3], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 16, [0; 16]);
    let mut bytes = native_stream(&info, &[], &[]);
    bytes.extend_from_slice(&[0xFF, 0xF8, 0x00, 0x00, 0x00, 0xFF]);
    bytes.extend_from_slice(&frame);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.pts, 0);
    assert_eq!(packet.data, frame);
}

#[test]
fn raw_frame_stream_is_found_after_false_sync_without_unbounded_resync() {
    let frame = constant_frame(0, 8_000, 8, 0, &[4], 16);
    let mut bytes = vec![0xFF, 0xF8, 0x00, 0x00, 0x00, 0x33, 0xFF, 0xF8];
    bytes.extend_from_slice(&frame);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    assert_eq!(
        demuxer.tracks()[0].params.codec,
        akousma_core::CodecId::Flac
    );
    let mut packet = Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, frame);
    assert!(!demuxer.next_packet(&mut packet).unwrap());

    let junk = vec![0xA5; 64];
    let error = FlacDemuxer::open(Cursor::new(junk), &DemuxOptions::new()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidHeader);
}

#[test]
fn a_frame_that_exceeds_the_packet_limit_is_not_split() {
    let frame = constant_frame(0, 8_000, 8, 0, &[2], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 16, [0; 16]);
    let bytes = native_stream(&info, &[], &[frame]);
    let options = DemuxOptions::new().with_limits(FormatLimits::new().with_max_packet_bytes(1));
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &options).unwrap();
    assert_eq!(
        demuxer
            .next_packet(&mut Packet::default())
            .unwrap_err()
            .kind,
        ErrorKind::LimitExceeded
    );
}

/// A reader that returns at most one byte per `read`, forcing the frame scan to
/// resume across many tiny reads.
struct DribbleReader {
    inner: Cursor<Vec<u8>>,
}

impl std::io::Read for DribbleReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.inner.read(&mut buf[..1])
    }
}

impl std::io::Seek for DribbleReader {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn frame_scan_survives_one_byte_reads() {
    let frames = [
        constant_frame(0, 8_000, 8, 0, &[5], 16),
        constant_frame(16, 8_000, 8, 0, &[-6], 16),
        constant_frame(32, 8_000, 8, 0, &[7], 16),
    ];
    let info = streaminfo(8_000, 1, 8, 16, 16, 48, [0; 16]);
    let bytes = native_stream(&info, &[], &frames);
    let reader = DribbleReader {
        inner: Cursor::new(bytes),
    };
    let mut demuxer = FlacDemuxer::open(reader, &DemuxOptions::new()).unwrap();
    let mut packet = Packet::default();
    for (index, frame) in frames.iter().enumerate() {
        assert!(demuxer.next_packet(&mut packet).unwrap());
        assert_eq!(packet.pts, (index * 16) as u64);
        assert_eq!(&packet.data, frame);
    }
    assert!(!demuxer.next_packet(&mut packet).unwrap());
}
