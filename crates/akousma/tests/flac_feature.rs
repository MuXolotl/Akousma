use akousma::{CodecParams, ErrorKind};
use akousma_core::ChannelMask;
use akousma_core::codec::CodecId;

#[test]
fn optional_feature_registers_native_demuxer_and_decoder() {
    let probe = akousma::default_probe();
    assert!(probe.formats().iter().any(|format| format.name == "flac"));

    let codecs = akousma::default_codecs();
    let descriptor = codecs.get(CodecId::Flac).expect("FLAC decoder registered");
    assert_eq!(descriptor.name, "flac");

    // WAVE_FORMAT_FLAC does not carry packetized FLAC frames or STREAMINFO;
    // the codec descriptor reports the missing packetizer explicitly.
    let params = CodecParams {
        codec: CodecId::Flac,
        sample_rate: 8_000,
        channels: 1,
        channel_mask: ChannelMask::MONO,
        bits_per_sample: 8,
        block_align: 0,
        delay: 0,
        padding: 0,
        total_frames: None,
        extra_data: Vec::new(),
    };
    assert_eq!(
        codecs
            .make(&params, &akousma::DecodeOptions::new())
            .err()
            .unwrap()
            .kind,
        ErrorKind::UnsupportedFeature
    );
}
