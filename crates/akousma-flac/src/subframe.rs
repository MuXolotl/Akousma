//! FLAC subframe dispatch and reconstruction.

use akousma_core::io::BitReaderMsb;
use akousma_core::{Error, ErrorKind};

use crate::predictor::{restore_fixed, restore_lpc};
use crate::residual::decode_residuals;

/// Decodes one channel subframe. `coded_bits` already includes the additional
/// side-channel bit where the frame's stereo assignment requires one.
pub(crate) fn decode_subframe(
    bits: &mut BitReaderMsb<'_>,
    block_size: usize,
    coded_bits: u8,
    samples: &mut [i64],
) -> Result<(), Error> {
    if samples.len() != block_size || !(1..=33).contains(&coded_bits) {
        return Err(ErrorKind::CorruptFrame.into());
    }
    if bits.read_bit()? {
        return Err(ErrorKind::CorruptFrame.into());
    }
    let kind = bits.read_bits(6)? as u8;
    let wasted = if bits.read_bit()? {
        bits.read_unary_zeros(u32::from(coded_bits - 1))?
            .checked_add(1)
            .ok_or(ErrorKind::CorruptFrame)? as u8
    } else {
        0
    };
    if wasted >= coded_bits {
        return Err(ErrorKind::CorruptFrame.into());
    }
    let sample_bits = coded_bits - wasted;
    match kind {
        0 => {
            let value = bits.read_signed(u32::from(sample_bits))?;
            samples.fill(value);
        }
        1 => {
            for sample in samples.iter_mut() {
                *sample = bits.read_signed(u32::from(sample_bits))?;
            }
        }
        8..=12 => {
            let order = usize::from(kind - 8);
            if order > block_size {
                return Err(ErrorKind::CorruptFrame.into());
            }
            read_warmup(bits, samples, order, sample_bits)?;
            decode_residuals(bits, block_size, order, samples)?;
            restore_fixed(samples, order)?;
        }
        32..=63 => {
            let order = usize::from(kind - 31);
            if order > block_size {
                return Err(ErrorKind::CorruptFrame.into());
            }
            read_warmup(bits, samples, order, sample_bits)?;
            let precision_code = bits.read_bits(4)? as u8;
            if precision_code == 15 {
                return Err(ErrorKind::CorruptFrame.into());
            }
            let precision = u32::from(precision_code + 1);
            let shift = bits.read_signed(5)? as i8;
            let mut coefficients = [0i32; 32];
            for coefficient in coefficients.iter_mut().take(order) {
                *coefficient = bits.read_signed(precision)? as i32;
            }
            decode_residuals(bits, block_size, order, samples)?;
            restore_lpc(samples, order, &coefficients, shift)?;
        }
        _ => return Err(ErrorKind::CorruptFrame.into()),
    }
    if wasted != 0 {
        for sample in samples.iter_mut() {
            *sample = sample
                .checked_shl(u32::from(wasted))
                .ok_or(ErrorKind::CorruptFrame)?;
        }
    }
    #[cfg(debug_assertions)]
    validate_samples(samples, coded_bits)?;
    Ok(())
}

fn read_warmup(
    bits: &mut BitReaderMsb<'_>,
    samples: &mut [i64],
    order: usize,
    sample_bits: u8,
) -> Result<(), Error> {
    for sample in samples.iter_mut().take(order) {
        *sample = bits.read_signed(u32::from(sample_bits))?;
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn validate_samples(samples: &[i64], width: u8) -> Result<(), Error> {
    let limit = 1i64 << (width - 1);
    if samples
        .iter()
        .any(|&sample| sample < -limit || sample >= limit)
    {
        return Err(ErrorKind::CorruptFrame.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_and_verbatim_subframes() {
        // CONSTANT: zero padding, type 0, no wasted bits, signed 8-bit -3.
        let mut bits = BitReaderMsb::new(&[0x00, 0xFD]);
        let mut samples = [0i64; 3];
        decode_subframe(&mut bits, 3, 8, &mut samples).unwrap();
        assert_eq!(samples, [-3; 3]);

        // VERBATIM: type 1 and two signed 8-bit samples.
        let mut bits = BitReaderMsb::new(&[0b0000_0010, 0b0000_0001, 0b1111_1111]);
        let mut samples = [0i64; 2];
        decode_subframe(&mut bits, 2, 8, &mut samples).unwrap();
        assert_eq!(samples, [1, -1]);
    }

    #[test]
    fn wasted_bits_are_restored_before_channel_reconstruction() {
        // CONSTANT -2 with one wasted zero bit => -4 at the output width.
        // Header: 0, type 0, wasted=1, unary 1; sample is signed 7-bit -2.
        let mut bits = BitReaderMsb::new(&[0x01, 0xFE]);
        let mut sample = [0i64; 1];
        decode_subframe(&mut bits, 1, 8, &mut sample).unwrap();
        assert_eq!(sample, [-4]);
    }

    #[test]
    fn reserved_subframe_type_is_rejected() {
        let mut bits = BitReaderMsb::new(&[0b0000_0100]);
        assert_eq!(
            decode_subframe(&mut bits, 1, 16, &mut [0])
                .unwrap_err()
                .kind,
            ErrorKind::CorruptFrame
        );
    }
}
