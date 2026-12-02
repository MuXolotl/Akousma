//! Decodes a FLAC file packet by packet and prints its format, length and
//! peak level.
//!
//! ```text
//! cargo run --example decode_flac --features flac -- path/to/file.flac
//! ```
//!
//! Without an argument, a generated one-second tone is decoded. The tone is
//! encoded inside the example as a minimal FLAC stream, one STREAMINFO block
//! plus fixed-blocksize frames with verbatim subframes, so no external file
//! is needed.

use std::fs::File;
use std::io::{BufReader, Cursor};

use akousma::checksum::{Crc8, Crc16};
use akousma::io::MediaSource;
use akousma::{AudioBuf, ChannelMask, DecodeOptions, DemuxOptions, Error, Hint, Packet};

/// Sample rate of the generated tone.
const RATE: u32 = 44_100;

/// MSB-first bit accumulator, matching the FLAC bit layout.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    len: usize,
}

impl BitWriter {
    /// Appends `width` bits of `value`, most significant bit first.
    fn bits(&mut self, value: u64, width: u32) {
        for shift in (0..width).rev() {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> shift) & 1 != 0 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 1 << (7 - self.len % 8);
            }
            self.len += 1;
        }
    }

    /// Appends the low `width` bits of a two's-complement sample.
    fn signed(&mut self, value: i32, width: u32) {
        let mask = (1u64 << width) - 1;
        self.bits((value as u64) & mask, width);
    }

    /// Returns the accumulated bytes. The final byte is zero-padded up to a
    /// byte boundary, which is where the frame footer starts.
    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// A one-second 440 Hz mono tone at 44 100 Hz, 16-bit, as a minimal FLAC
/// stream. The STREAMINFO MD5 stays zero, which marks the digest as absent
/// and skips the end-of-stream verification.
fn tone() -> Vec<u8> {
    // Block-size code 5 means 144 << 5 samples per frame; ten frames give
    // the one-second length at 44 100 Hz.
    const BLOCK: u16 = 144 << 5;
    const FRAMES: usize = 10;

    let samples: Vec<i32> = (0..u32::try_from(FRAMES).expect("frame count") * u32::from(BLOCK))
        .map(|n| {
            let phase = 2.0 * std::f32::consts::PI * 440.0 * n as f32 / RATE as f32;
            (phase.sin() * 16_000.0) as i32
        })
        .collect();

    let mut stream = b"fLaC".to_vec();
    // STREAMINFO is the only metadata block; 0x80 marks it as the last one
    // and the 24-bit length that follows is 34 bytes.
    stream.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    let mut info = [0u8; 34];
    info[..2].copy_from_slice(&BLOCK.to_be_bytes()); // min block size
    info[2..4].copy_from_slice(&BLOCK.to_be_bytes()); // max block size
    // Sample rate, channels-1 (mono), bits-1 (16) and total samples,
    // packed MSB-first into the eight bytes after the block sizes.
    let packed = (u64::from(RATE) << 44) | (15u64 << 36) | samples.len() as u64;
    info[10..18].copy_from_slice(&packed.to_be_bytes());
    stream.extend_from_slice(&info);

    for (index, frame) in samples.chunks(BLOCK as usize).enumerate() {
        // Sync, fixed blocking, block-size code 5, sample-rate code 0 (take
        // the STREAMINFO value), mono, 16-bit sample-size code 4, then the
        // frame number and the CRC-8 over everything before it.
        let mut header = vec![
            0xFF,
            0xF8,
            0x50,
            0x08,
            u8::try_from(index).expect("frame count"),
        ];
        let mut crc = Crc8::new();
        crc.update(&header);
        header.push(crc.value());

        // Verbatim subframe: a zero padding bit, subframe type 1, no wasted
        // bits, then the samples as 16-bit two's-complement values.
        let mut bits = BitWriter::default();
        bits.bits(0, 1);
        bits.bits(1, 6);
        bits.bits(0, 1);
        for &sample in frame {
            bits.signed(sample, 16);
        }
        let payload = bits.finish();

        let mut packet = header;
        packet.extend_from_slice(&payload);
        // Frame footer: the CRC-16 over header and payload.
        let mut crc = Crc16::flac();
        crc.update(&packet);
        stream.extend_from_slice(&packet);
        stream.extend_from_slice(&crc.value().to_be_bytes());
    }
    stream
}

fn run(source: Box<dyn MediaSource>) -> Result<(), Error> {
    let probed = akousma::default_probe().open(
        &Hint::new().with_extension("flac"),
        source,
        &DemuxOptions::new(),
    )?;
    let mut demuxer = probed.demuxer;
    let track = demuxer.default_track().expect("one track").clone();
    let params = &track.params;
    println!(
        "{}: {:?}, {} Hz, {} channels, {} bits",
        probed.format, params.codec, params.sample_rate, params.channels, params.bits_per_sample
    );

    let mut decoder = akousma::default_codecs().make(params, &DecodeOptions::new())?;
    // The decoder reshapes the buffer to the stream on the first packet.
    let mut buf = AudioBuf::f32(1, params.sample_rate, ChannelMask::EMPTY)?;
    let mut packet = Packet::default();
    let mut interleaved = Vec::new();
    let (mut frames, mut peak) = (0usize, 0f32);
    while demuxer.next_packet(&mut packet)? {
        decoder.decode(&packet, &mut buf)?;
        interleaved.resize(buf.samples(), 0.0);
        buf.copy_interleaved_f32(&mut interleaved)?;
        frames += buf.frames();
        peak = interleaved.iter().fold(peak, |peak, s| peak.max(s.abs()));
    }
    let seconds = frames as f64 / f64::from(params.sample_rate);
    println!("{frames} frames ({seconds:.3} s), peak {peak:.3}");
    for revision in demuxer.metadata().iter() {
        for tag in &revision.tags {
            println!("{}: {:?}", tag.raw.key, tag.raw.value);
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source: Box<dyn MediaSource> = match std::env::args_os().nth(1) {
        Some(path) => Box::new(BufReader::new(File::open(path)?)),
        None => Box::new(Cursor::new(tone())),
    };
    run(source)?;
    Ok(())
}
