use std::io::Cursor;

use akousma_core::probe::Demuxer;
use akousma_core::{DemuxOptions, ErrorKind, FormatLimits};
use akousma_flac::FlacDemuxer;

use crate::common::{
    base64, constant_frame, native_stream, picture_block, streaminfo, vorbis_comment,
};

#[test]
fn reads_streaminfo_comments_and_picture_blocks_in_file_order() {
    let picture = picture_block(3, b"image/png", "front", b"cover bytes");
    let encoded_picture = base64(&picture);
    let title = "TITLE=\u{0422}\u{0435}\u{0441}\u{0442}\u{043E}\u{0432}\u{044B}\u{0439} \u{0437}\u{0432}\u{0443}\u{043A}".as_bytes();
    let cover = format!("METADATA_BLOCK_PICTURE={encoded_picture}");
    let comments = vorbis_comment(&[title, cover.as_bytes()]);
    let extra = [(4u8, comments), (6u8, picture)];
    let frame = constant_frame(0, 8_000, 16, 0, &[1234], 16);
    let digest = [0; 16];
    let info = streaminfo(8_000, 1, 16, 16, 16, 16, digest);
    let bytes = native_stream(&info, &extra, &[frame]);

    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    let track = &demuxer.tracks()[0];
    assert_eq!(track.params.extra_data, info);
    assert_eq!(track.params.total_frames, Some(16));
    assert_eq!(
        (track.time_base.numer(), track.time_base.denom()),
        (1, 8_000)
    );

    let revisions: Vec<_> = demuxer.metadata().iter().collect();
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[0].tags[0].raw.key, "TITLE");
    assert_eq!(
        revisions[0].tags[0].raw.value,
        akousma_core::meta::RawValue::Text(
            "\u{0422}\u{0435}\u{0441}\u{0442}\u{043E}\u{0432}\u{044B}\u{0439} \u{0437}\u{0432}\u{0443}\u{043A}".into(),
        )
    );
    assert_eq!(revisions[0].visuals[0].data, b"cover bytes");
    assert_eq!(revisions[1].visuals[0].data, b"cover bytes");
}

#[test]
fn unknown_metadata_is_skipped_and_read_metadata_false_keeps_audio_extent() {
    let unknown_application = (2u8, b"TEST\x01\x02\x03".to_vec());
    let comments = (4u8, vorbis_comment(&[b"TITLE=hidden"]));
    let extra = [unknown_application, comments];
    let frame = constant_frame(0, 8_000, 8, 0, &[5], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 16, [0; 16]);
    let bytes = native_stream(&info, &extra, std::slice::from_ref(&frame));

    let options = DemuxOptions::new().with_read_metadata(false);
    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &options).unwrap();
    assert!(demuxer.metadata().is_empty());
    let mut packet = akousma_core::Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, frame);
    assert!(!demuxer.next_packet(&mut packet).unwrap());
}

#[test]
fn metadata_byte_budget_is_shared_with_native_blocks() {
    let frame = constant_frame(0, 8_000, 8, 0, &[0], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 16, [0; 16]);
    let bytes = native_stream(&info, &[], &[frame]);
    let options = DemuxOptions::new().with_limits(FormatLimits::new().with_max_metadata_bytes(33));
    let error = FlacDemuxer::open(Cursor::new(bytes), &options).unwrap_err();
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
}

#[test]
fn leading_id3v2_is_skipped_by_direct_open() {
    let frame = constant_frame(0, 8_000, 8, 0, &[0], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 16, [0; 16]);
    let mut bytes = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
    bytes.extend(native_stream(&info, &[], std::slice::from_ref(&frame)));

    let mut demuxer = FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new()).unwrap();
    assert_eq!(demuxer.metadata().len(), 1);
    let mut packet = akousma_core::Packet::default();
    assert!(demuxer.next_packet(&mut packet).unwrap());
    assert_eq!(packet.data, frame);
}

#[test]
fn invalid_streaminfo_position_or_size_is_rejected() {
    let frame = constant_frame(0, 8_000, 8, 0, &[0], 16);
    let info = streaminfo(8_000, 1, 8, 16, 16, 16, [0; 16]);
    let mut bytes = b"fLaC".to_vec();
    bytes.extend_from_slice(&[0x80, 0, 0, 33]);
    bytes.extend_from_slice(&info[..33]);
    bytes.extend_from_slice(&frame);
    assert_eq!(
        FlacDemuxer::open(Cursor::new(bytes), &DemuxOptions::new())
            .unwrap_err()
            .kind,
        ErrorKind::InvalidHeader
    );
}
