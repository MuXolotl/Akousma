//! End-of-stream boundaries of the native FLAC facade.

#![cfg(feature = "flac")]

use std::io::Cursor;

use akousma::meta::StandardTag;
use akousma::{DemuxOptions, ErrorKind, Hint, Packet};

/// A committed fuzz seed: a valid native FLAC stream of two constant frames,
/// mono 16-bit, 384 samples, ending exactly at the last frame CRC-16.
const SEED: &[u8] = include_bytes!("../../../tools/fuzz/seeds/probe/flac-constant-s16-mono");

fn id3v1(title: &str) -> Vec<u8> {
    let mut tag = vec![0u8; 128];
    tag[..3].copy_from_slice(b"TAG");
    tag[3..3 + title.len()].copy_from_slice(title.as_bytes());
    tag
}

#[test]
fn the_stream_must_end_at_the_last_frame_crc() {
    let clean = akousma::decode_bytes(SEED.to_vec()).unwrap();
    assert_eq!(clean.samples.len(), 384);

    // Opened directly, the bytes after the final frame are read as the last
    // two bytes of the last packet, so the frame CRC-16 no longer matches.
    let mut with_tail = SEED.to_vec();
    with_tail.extend_from_slice(b"trailing");
    let err = akousma::decode_bytes(with_tail).unwrap_err();
    assert_eq!(err.kind, ErrorKind::ChecksumMismatch);
}

#[test]
fn the_probe_removes_trailing_tags_before_the_demuxer() {
    let mut file = SEED.to_vec();
    file.extend_from_slice(&id3v1("Last"));
    let mut probed = akousma::default_probe()
        .open(
            &Hint::new().with_extension("flac"),
            Cursor::new(file),
            &DemuxOptions::new(),
        )
        .unwrap();
    let mut packet = Packet::default();
    let mut samples = 0u64;
    while probed.demuxer.next_packet(&mut packet).unwrap() {
        samples += u64::from(packet.duration);
    }
    assert_eq!(samples, 384);

    let titles: Vec<String> = probed
        .demuxer
        .metadata()
        .iter()
        .flat_map(|revision| &revision.tags)
        .filter_map(|tag| match &tag.standard {
            Some(StandardTag::TrackTitle(title)) => Some(title.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(titles, ["Last"]);
}
