# akousma-flac

Pure-Rust native FLAC demuxer and packet-based FLAC frame decoder for Akousma.

The demuxer accepts native `fLaC` streams (and bounded header-synchronized
streams without the marker), exposes FLAC metadata, and emits one complete
frame per packet. The decoder is container-agnostic and can be used with any
packet source whose codec parameters carry the 34-byte STREAMINFO body.

Enable the `flac` feature in the `akousma` facade to register both components.
Each track uses `TimeBase(1, sample_rate)`, packet PTS and duration are in
sample frames, and `CodecParams.extra_data` is exactly the 34-byte STREAMINFO
body. The decoder validates FLAC header CRC-8 and frame CRC-16 when requested.
It checks STREAMINFO's PCM MD5 only after an uninterrupted full decode from
sample zero through a clean end of stream.

WAVE_FORMAT_FLAC is intentionally rejected with `UnsupportedFeature`: WAVE
currently exposes arbitrary block fragments, and this release has no
codec-specific packetizer to reassemble complete FLAC frames.
