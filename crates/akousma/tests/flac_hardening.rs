//! Mutation campaign for the FLAC decoder, mirroring [`hardening`](./hardening.rs).
//!
//! The WAV suite proves the container layer survives corrupted bytes. FLAC is
//! different: a frame header is a handful of coded-number fields that select
//! allocation sizes, LPC orders, Rice partitioning and escape values, so the
//! interesting failures live one layer deeper. This suite builds valid streams
//! in memory — no fixture download, so it runs offline and on every push —
//! then flips bytes in the metadata blocks and frame headers, and asks three
//! questions of every mutant:
//!
//! 1. it never panics (including overflow panics in debug builds),
//! 2. it never allocates without bound — every decoded sample count stays
//!    under `file.len() * 32_768 + 64` f32s,
//! 3. a corrupted stream is either rejected or decoded within that bound, and
//!    the untouched seeds still decode to exactly the expected length.
//!
//! Rejection is not a failure mode here; silently accepting garbage is. So
//! the campaign also asserts that each outcome accounts for more than 5% of
//! the runs.
//!
//! # The output bound
//!
//! Unlike PCM, FLAC has no linear samples-per-byte bound: a CONSTANT
//! subframe encodes a whole block in a couple of bytes. The tightest
//! legitimate worst case is an 8-channel, 4-bit, 65535-sample frame: about
//! 22 bytes for 524280 samples, roughly 23.8k samples per input byte. The
//! bound above leaves headroom over that figure while still catching a forged
//! header that drives the output buffer toward gigabytes.

#![cfg(feature = "flac")]

use akousma::checksum::{Crc8, Crc16};

/// Mutants per campaign. Deterministic, like the WAV suite.
const RUNS: usize = 3000;

/// Largest sample count a mutant may legitimately produce per input byte;
/// see the module documentation for the derivation.
const BOUND_PER_BYTE: usize = 32_768;

/// A small xorshift64* PRNG: deterministic, no dependencies.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// MSB-first bit writer, padded to a byte boundary with zeros.
struct BitPacker {
    bytes: Vec<u8>,
    fill: u8,
    used: u32,
}

impl BitPacker {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            fill: 0,
            used: 0,
        }
    }

    fn push(&mut self, value: u32, width: u32) {
        for shift in (0..width).rev() {
            self.fill = (self.fill << 1) | ((value >> shift) & 1) as u8;
            self.used += 1;
            if self.used == 8 {
                self.bytes.push(self.fill);
                self.fill = 0;
                self.used = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.used > 0 {
            self.fill <<= 8 - self.used;
            self.bytes.push(self.fill);
        }
        self.bytes
    }
}

/// The 34-byte STREAMINFO body: 192-sample blocks at `rate` hertz,
/// `channels` x `bps`, `total_samples` interleaved frames, no MD5 digest.
fn streaminfo(rate: u32, channels: u8, bps: u8, total_samples: u32) -> [u8; 34] {
    let mut info = [0u8; 34];
    // Minimum block size 0 (unknown, as many encoders write), maximum 192.
    info[2..4].copy_from_slice(&192u16.to_be_bytes());
    // Minimum and maximum frame size stay 0 (unknown).
    let packed = (u64::from(rate) << 44)
        | (u64::from(channels - 1) << 41)
        | (u64::from(bps - 1) << 36)
        | u64::from(total_samples);
    info[10..18].copy_from_slice(&packed.to_be_bytes());
    // The MD5 field stays all zero: the format's convention for "no digest
    // supplied", which is also what makes the decoder skip MD5 verification
    // at finalize. A placeholder digest would only produce a mismatch.
    info
}

/// Appends one metadata block: `[is-last|type]` plus a 24-bit big-endian
/// length, then the payload (RFC 9639 section 6).
fn meta_block(out: &mut Vec<u8>, block_type: u8, last: bool, payload: &[u8]) {
    out.push((u8::from(last) << 7) | block_type);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(payload);
}

/// A CONSTANT subframe: zero pad bit, type 0, no wasted bits, then the
/// signed sample value in `bps` bits. Three bytes at 16 bit, four at 24.
fn constant_subframe(bps: u8, value: i32) -> Vec<u8> {
    let mut bits = BitPacker::new();
    bits.push(0, 1);
    bits.push(0, 6);
    bits.push(0, 1);
    bits.push(value as u32, u32::from(bps));
    bits.finish()
}

fn bps_code(bps: u8) -> u8 {
    match bps {
        16 => 4,
        24 => 6,
        _ => unreachable!("seeds use 16 or 24 bit"),
    }
}

/// One complete frame: header with a valid CRC-8, `channels` CONSTANT
/// subframes, then the big-endian CRC-16 over header and subframes.
///
/// Block size code 1 is the fixed 192-sample size, so the header needs no
/// hint bytes; the frame number is a single coded-number byte for 0..=127.
fn frame(number: u8, rate_code: u8, channels: u8, bps: u8, value: i32) -> Vec<u8> {
    let mut body = Vec::with_capacity(32);
    body.push(0xFF); // sync code, first byte
    body.push(0xF8); // sync tail, reserved 0, fixed blocking strategy
    body.push((1u8 << 4) | rate_code); // block size code 1 (192), rate code
    body.push(((channels - 1) << 4) | (bps_code(bps) << 1)); // assignment, size
    body.push(number); // frame number, fixed blocking
    let mut crc8 = Crc8::new();
    crc8.update(&body);
    body.push(crc8.value());

    let mut out = body;
    for channel in 0..channels {
        out.extend_from_slice(&constant_subframe(bps, value + i32::from(channel)));
    }
    let mut crc16 = Crc16::flac();
    crc16.update(&out);
    out.extend_from_slice(&crc16.value().to_be_bytes());
    out
}

/// A seed stream and what it must decode to: the exact interleaved sample
/// count, and the offset of the first frame (mutation bias target).
struct Seed {
    bytes: Vec<u8>,
    samples: usize,
    frame_start: usize,
}

fn build_seed(
    channels: u8,
    bps: u8,
    rate: u32,
    rate_code: u8,
    frames: usize,
    vorbis: bool,
) -> Seed {
    let value: i32 = if bps == 16 { 0x1234 } else { 0x12_3456 };
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    let total_samples = (frames * 192) as u32;
    if vorbis {
        meta_block(
            &mut out,
            0,
            false,
            &streaminfo(rate, channels, bps, total_samples),
        );
        // The declared field length must match the bytes exactly: the Vorbis
        // comment parser rejects any payload it does not consume to the end.
        // The layout is the standard one: vendor string length and bytes, the
        // comment count, then every `KEY=VALUE` field with its own length.
        const COMMENT: &[u8] = b"AKOUMA_TEST=1";
        const VENDOR: &[u8] = b"akousma";
        let mut comment = Vec::new();
        comment.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
        comment.extend_from_slice(VENDOR);
        comment.extend_from_slice(&1u32.to_le_bytes());
        comment.extend_from_slice(&(COMMENT.len() as u32).to_le_bytes());
        comment.extend_from_slice(COMMENT);
        meta_block(&mut out, 4, false, &comment);
        meta_block(&mut out, 1, true, &[0x5A; 16]);
    } else {
        meta_block(
            &mut out,
            0,
            true,
            &streaminfo(rate, channels, bps, total_samples),
        );
    }

    let frame_start = out.len();
    for number in 0..frames {
        out.extend_from_slice(&frame(number as u8, rate_code, channels, bps, value));
    }
    // The stream ends exactly at the last frame's CRC-16: the decoder locates
    // a frame footer as the final two bytes of the last packet, so any
    // trailing bytes would be read as the checksum of the last frame.

    Seed {
        samples: frames * 192 * usize::from(channels),
        bytes: out,
        frame_start,
    }
}

/// The seed pool: every combination of channels, bit depth, sample rate,
/// frame count and metadata shape the builders produce.
fn seeds() -> Vec<Seed> {
    let mut pool = Vec::new();
    for (channels, bps) in [(1u8, 16u8), (1, 24), (2, 16), (2, 24)] {
        for (rate, rate_code) in [(48_000u32, 10u8), (44_100, 9)] {
            for frames in [2usize, 3] {
                for vorbis in [false, true] {
                    pool.push(build_seed(channels, bps, rate, rate_code, frames, vorbis));
                }
            }
        }
    }
    pool
}

/// Mutates in place, mirroring the WAV campaign's four branches: bit flip,
/// hard byte, truncation, and a corrupted 4-byte field (here big-endian,
/// matching FLAC's length and coded-number encodings). Half of the time the
/// touched offset is biased into the frame region, where the interesting
/// validation lives.
fn mutate(rng: &mut Rng, file: &mut Vec<u8>, frame_start: usize) {
    if file.is_empty() {
        return;
    }
    match rng.below(4) {
        0 => {
            let at = pick(rng, file.len(), frame_start);
            file[at] ^= 1u8 << rng.below(8);
        }
        1 => {
            let at = pick(rng, file.len(), frame_start);
            file[at] = [0x00, 0xFF, 0x80, 0x7F][rng.below(4)];
        }
        2 => {
            let cut = rng.below(file.len() + 1);
            file.truncate(cut);
        }
        _ => {
            if file.len() >= 4 {
                let at = if frame_start + 4 <= file.len() && rng.below(2) == 0 {
                    frame_start + rng.below(file.len() - frame_start - 4)
                } else {
                    rng.below(file.len() - 3)
                };
                let value = match rng.below(4) {
                    0 => u32::MAX,
                    1 => 0x7FFF_FFFF,
                    2 => 0,
                    _ => rng.next() as u32,
                };
                file[at..at + 4].copy_from_slice(&value.to_be_bytes());
            }
        }
    }
}

/// A mutation offset: half the time inside the frame region, otherwise
/// anywhere in the file.
fn pick(rng: &mut Rng, len: usize, frame_start: usize) -> usize {
    if rng.below(2) == 0 && frame_start < len {
        frame_start + rng.below(len - frame_start)
    } else {
        rng.below(len)
    }
}

#[test]
fn mutated_flac_files_never_panic_or_overallocate() {
    let seeds = seeds();
    // Every seed decodes cleanly to exactly the expected length before any
    // mutation: a sanity floor that also validates the stream builders.
    for (index, seed) in seeds.iter().enumerate() {
        let audio = akousma::decode_bytes(seed.bytes.clone()).unwrap_or_else(|e| {
            panic!("seed {index}: valid stream rejected: {e}");
        });
        assert_eq!(
            audio.samples.len(),
            seed.samples,
            "seed {index}: decoded {} samples, expected {}",
            audio.samples.len(),
            seed.samples
        );
    }

    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut decoded = 0usize;
    let mut rejected = 0usize;
    for _ in 0..RUNS {
        let seed = &seeds[rng.below(seeds.len())];
        let mut file = seed.bytes.clone();
        let mutations = 1 + rng.below(3);
        for _ in 0..mutations {
            mutate(&mut rng, &mut file, seed.frame_start);
        }
        let bound = file.len() * BOUND_PER_BYTE + 64;
        match akousma::decode_bytes(file.clone()) {
            Ok(audio) => {
                // Samples are bounded by the input's compressibility, not by
                // forged headers: no mutant may drive the output buffer far
                // past what its bytes could legitimately encode.
                assert!(
                    audio.samples.len() <= bound,
                    "unbounded output: {} samples from a {} byte mutant (bound {bound})",
                    audio.samples.len(),
                    file.len()
                );
                decoded += 1;
            }
            Err(_) => rejected += 1,
        }
    }
    // The campaign must exercise both outcomes, not silently decode nothing
    // or reject everything.
    assert_eq!(decoded + rejected, RUNS);
    assert!(
        decoded > RUNS / 20 && rejected > RUNS / 20,
        "decoded {decoded}, rejected {rejected}: the campaign is not \
         exercising both outcomes"
    );
}

/// The FLAC seeds committed for the fuzz targets must stay valid streams.
/// `tools/fuzz` is a standalone package outside the workspace, so nothing
/// else checks them, and libFuzzer skips a seed its target cannot open
/// without reporting it — a stale seed would shrink the fuzzing surface.
/// The seek seeds carry the 16-byte seek header the `seek` target parses
/// before the file; the file itself must decode to the same samples as its
/// probe twin.
#[test]
fn fuzz_seeds_decode_as_expected() {
    let probe: &[(&str, &[u8], usize)] = &[
        (
            "flac-constant-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/probe/flac-constant-s16-mono"),
            384,
        ),
        (
            "flac-constant-s24-stereo",
            include_bytes!("../../../tools/fuzz/seeds/probe/flac-constant-s24-stereo"),
            768,
        ),
        (
            "flac-verbatim-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/probe/flac-verbatim-s16-mono"),
            384,
        ),
        (
            "flac-fixed-rice-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/probe/flac-fixed-rice-s16-mono"),
            192,
        ),
        (
            "flac-lpc-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/probe/flac-lpc-s16-mono"),
            192,
        ),
    ];
    for (name, bytes, expected) in probe {
        let audio = akousma::decode_bytes(bytes.to_vec())
            .unwrap_or_else(|e| panic!("probe seed {name}: {e}"));
        assert_eq!(audio.samples.len(), *expected, "probe seed {name}");
    }

    let seek: &[(&str, &[u8], usize)] = &[
        (
            "flac-constant-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/seek/flac-constant-s16-mono"),
            384,
        ),
        (
            "flac-verbatim-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/seek/flac-verbatim-s16-mono"),
            384,
        ),
        (
            "flac-lpc-s16-mono",
            include_bytes!("../../../tools/fuzz/seeds/seek/flac-lpc-s16-mono"),
            192,
        ),
    ];
    for (name, bytes, expected) in seek {
        let file = &bytes[16..];
        let audio = akousma::decode_bytes(file.to_vec())
            .unwrap_or_else(|e| panic!("seek seed {name}: {e}"));
        assert_eq!(audio.samples.len(), *expected, "seek seed {name}");
    }
}
