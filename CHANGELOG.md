# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

---

## [0.2.1] — 2026-12-04

### Performance

- FLAC decoding is faster: Rice-coded residuals and verbatim samples are read
  several at a time from one bit-reader look-ahead window, decoded samples are
  range-checked without a per-sample branch, and the demuxer sizes each frame
  read from the previous frame instead of a fixed 8 KiB block. Streams with
  small blocks or verbatim subframes gain the most. The output is
  bit-identical.
- `Md5` is faster: each step uses equivalent forms of the RFC 1321 round
  functions with a shorter dependency chain. FLAC whole-stream verification
  uses it.

---

## [0.2.0] — 2026-12-02

### Added

- Add the `akousma-flac` crate and the optional `flac` feature: native FLAC
  demuxing, frame decoding, seeking and checksum verification. A seek lands on
  the nearest complete frame at or before the requested sample.
- Parse Vorbis Comment fields and FLAC `PICTURE` metadata in `akousma-meta`.
- Add typed `ErrorReason` and `ChecksumKind`, `IntegrityStatus::NotChecked`,
  and public incremental CRC-8, CRC-16, CRC-32 and MD5 checksum types.
- Add `Packet::checksum_verified`: a demuxer can hand the decoder a frame
  checksum it already verified, and the decoder skips recomputing it.
- Add `WavReason` and `ErrorReason::Wav`, naming the field behind a WAVE
  format rejection. The error kind is unchanged; the reason adds detail.
- Add `pcm::decode_interleaved_f32` and `pcm::decode_interleaved_f32_into`,
  decoding a PCM or G.711 packet straight to interleaved `f32` without the
  planar round-trip. `decode_file` and `decode_bytes` use the direct path:
  about 1.7x faster end to end for 16-bit and float input, 24-bit about 1.2x,
  bit-identical samples.
- Add `MetadataLog::into_revisions`. `decode_file` and `decode_bytes` move the
  metadata log and chapters out of the demuxer instead of cloning them, so a
  stream with a multi-megabyte cover picture is no longer copied once per call.

### Changed

- `Decoder::finalize` takes `DecodeEnd` so callers distinguish a clean end of
  stream from incomplete packet delivery.
- `AudioBuf::copy_interleaved_f32` and `AudioBuf::copy_interleaved_i16` return
  `Result<usize, Error>` instead of panicking on a short output slice: a short
  buffer yields `ErrorKind::InvalidData` and is left untouched.

### Performance

- Stereo interleaving in `AudioBuf` is faster for every sample type and both
  output forms: the stereo path is a single zipped loop that vectorizes. The
  output is bit-identical.
- `decode_file` and `decode_bytes` reserve the interleaved output up front when
  the stream declares its length, capped at 2^29 samples with `try_reserve`, so
  a corrupt header cannot force a big allocation. Long streams avoid geometric
  growth; the samples are bit-identical.

---

## [0.1.1] — 2026-11-24

### Changed

- `DemuxOptions` and `DecodeOptions` are `#[non_exhaustive]`, so an option can
  be added without a breaking change. Both are built with `new` and the
  `with_` setters.
- `CodecParams` stays exhaustive on purpose: a decoder may build one to
  describe its output.

### Fixed

- A file whose audio was found no longer depends on `read_metadata` when a
  trailing chunk runs past the end of the source: both modes give the same
  samples, as FFmpeg does. A chunk that does not fit the source before the
  audio is still rejected.

### Performance

- Converting 16-bit stereo planes to `f32` is faster: the stereo path is a
  zipped loop that vectorizes, the generic path stays scalar. The output is
  bit-identical.

---

## [0.1.0] — 2026-11-23

### Added

- The `akousma`, `akousma-core`, `akousma-meta` and `akousma-wav` crates.
- WAVE support for RIFF, RIFX, RF64, BW64 and Sony Wave64, with PCM, IEEE float,
  G.711 A-law and μ-law, IMA ADPCM and Microsoft ADPCM decoding.
- Reading ID3v1, ID3v2, APE, Lyrics3 v2.00 and WAVE metadata, including
  cover art and chapters.
- Packet-based decoding, seeking, gapless trimming and configurable packet, probe and metadata limits.
- Tools for benchmarking, checking decoded output, comparing libraries and fuzzing; timed head-to-head runs rotate the order of in-process libraries to reduce timing bias.
- A release workflow: it sets the version, waits for CI on the resulting commit and then tags, writes the release and publishes the four crates to crates.io in dependency order.
- A generated [WAVE comparison](docs/comparison/wav.md) for a corpus of 40 files.

### Known limitations

- In a streamed RIFF or RIFX file (`data` size `0xFFFF_FFFF`, or a `data` size
  of 0 in a container with no declared bound) the audio runs to the end of the
  container. Trailing `LIST`, `id3 `, ID3v1, APE or Lyrics3 data after such
  audio is decoded as audio and read as no metadata: the header cannot tell
  those bytes from samples.
- A Wave64 root that ends exactly eight bytes inside the source, as written by
  some muxers that reused RIFF arithmetic, is accepted and the container end is
  raised to the end of the source. Any other root that ends inside the source
  is an invalid header.
- [`decode_file`](crates/akousma/README.md) collects samples as `f32`, so
  32- and 64-bit integer and 64-bit float sources can lose precision. The
  decoders keep at most 32 bits of integer precision.

---

[Unreleased]: https://github.com/MuXolotl/Akousma/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/MuXolotl/Akousma/releases/tag/v0.2.1
[0.2.0]: https://github.com/MuXolotl/Akousma/releases/tag/v0.2.0
[0.1.1]: https://github.com/MuXolotl/Akousma/releases/tag/v0.1.1
[0.1.0]: https://github.com/MuXolotl/Akousma/releases/tag/v0.1.0
