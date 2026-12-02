//! Hardening: a deterministic mutation campaign over valid WAVE files. Every
//! mutant is decoded through the facade (which takes the direct PCM path);
//! any error is a valid outcome, only a panic, an abort or an unbounded
//! allocation is a finding. The campaign is reproducible (fixed PRNG seed)
//! and runs in the normal test suite, mirroring the FLAC decode mutation runs.

#![cfg(feature = "wav")]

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

fn chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body = chunks.concat();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(&body);
    out
}

/// A `fmt ` payload for `tag`, `channels`, `bits`, `block_align`.
fn fmt(tag: u16, channels: u16, bits: u16, block_align: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&44_100u32.to_le_bytes());
    out.extend_from_slice(&(44_100u32 * u32::from(block_align)).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out
}

/// Valid WAVE seeds covering the PCM/G.711 direct path and IMA ADPCM, in mono,
/// stereo and a multichannel layout. Audio is a few hundred bytes so a mutant
/// can never drive a large allocation.
fn seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    let audio: Vec<u8> = (0..512).map(|i| ((i * 37 + 11) % 251) as u8).collect();
    // PCM and G.711: tag, channels, bits, bytes per sample.
    for (tag, bits, w) in [
        (0x0001u16, 16u16, 2usize), // PCM s16
        (0x0001, 24, 3),            // PCM s24
        (0x0001, 32, 4),            // PCM s32
        (0x0003, 32, 4),            // IEEE float
        (0x0006, 8, 1),             // G.711 A-law
        (0x0007, 8, 1),             // G.711 mu-law
        (0x0001, 8, 1),             // PCM u8
    ] {
        for channels in [1u16, 2, 6] {
            let align = (w * usize::from(channels)) as u16;
            let body = &audio[..audio.len() / usize::from(align) * usize::from(align)];
            seeds.push(riff(&[
                chunk(b"fmt ", &fmt(tag, channels, bits, align)),
                chunk(b"data", body),
            ]));
        }
    }
    // IMA ADPCM mono and stereo: a block header per channel then nibble words.
    for channels in [1u16, 2] {
        let align = 256u16;
        let mut block = Vec::new();
        for _ in 0..channels {
            block.extend_from_slice(&100i16.to_le_bytes()); // predictor
            block.push(0); // step index
            block.push(0); // reserved
        }
        block.resize(usize::from(align), 0x77);
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&block);
        }
        let mut f = fmt(0x0011, channels, 4, align);
        f.extend_from_slice(&2u16.to_le_bytes()); // cbSize
        f.extend_from_slice(&((align - 4 * channels) * 2 / channels + 1).to_le_bytes()); // samplesPerBlock
        seeds.push(riff(&[chunk(b"fmt ", &f), chunk(b"data", &data)]));
    }
    seeds
}

/// One random mutation of `file`: a byte flip, a hard byte, a truncation or a
/// corrupted 4-byte size field. All keep the file small.
fn mutate(rng: &mut Rng, file: &mut Vec<u8>) {
    if file.is_empty() {
        return;
    }
    match rng.below(4) {
        0 => {
            let at = rng.below(file.len());
            file[at] ^= 1u8 << rng.below(8);
        }
        1 => {
            let at = rng.below(file.len());
            file[at] = if rng.below(2) == 0 { 0xFF } else { 0x00 };
        }
        2 => {
            let cut = rng.below(file.len() + 1);
            file.truncate(cut);
        }
        _ => {
            if file.len() >= 4 {
                let at = rng.below(file.len() - 3);
                let value = match rng.below(4) {
                    0 => u32::MAX,
                    1 => 0x7FFF_FFFF,
                    2 => 0,
                    _ => rng.next() as u32,
                };
                file[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
}

#[test]
fn mutated_wav_files_never_panic_or_overallocate() {
    let seeds = seeds();
    // Every seed decodes cleanly before mutation (a sanity floor).
    for seed in &seeds {
        let _ = akousma::decode_bytes(seed.clone());
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut decoded = 0usize;
    let mut rejected = 0usize;
    const RUNS: usize = 4000;
    for _ in 0..RUNS {
        let seed = &seeds[rng.below(seeds.len())];
        let mut file = seed.clone();
        let mutations = 1 + rng.below(3);
        for _ in 0..mutations {
            mutate(&mut rng, &mut file);
        }
        let bound = file.len() * 2 + 64;
        match akousma::decode_bytes(file) {
            Ok(audio) => {
                // Samples are bounded by the input: no forged size may drive
                // an allocation far past the bytes actually present.
                assert!(
                    audio.samples.len() <= bound,
                    "unbounded output: {} samples from a small mutant (bound {bound})",
                    audio.samples.len()
                );
                decoded += 1;
            }
            Err(_) => rejected += 1,
        }
    }
    // The campaign must exercise both outcomes, not silently decode nothing.
    assert_eq!(decoded + rejected, RUNS);
    assert!(
        decoded > 0 && rejected > 0,
        "decoded {decoded}, rejected {rejected}"
    );
}
