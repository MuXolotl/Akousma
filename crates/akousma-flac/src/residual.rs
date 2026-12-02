//! Partitioned Rice residuals (RFC 9639 §9.2.7).

use akousma_core::io::BitReaderMsb;
use akousma_core::{Error, ErrorKind};

const FOLDED_LIMIT: u64 = (1u64 << 32) - 2;

/// Decodes residual samples into `output[order..]`; the predictor warm-up
/// samples in `output[..order]` are left unchanged.
pub(crate) fn decode_residuals(
    bits: &mut BitReaderMsb<'_>,
    block_size: usize,
    order: usize,
    output: &mut [i64],
) -> Result<(), Error> {
    if output.len() != block_size || order > block_size {
        return Err(ErrorKind::CorruptFrame.into());
    }
    let method = bits.read_bits(2)? as u8;
    let parameter_bits = match method {
        0 => 4,
        1 => 5,
        _ => return Err(ErrorKind::CorruptFrame.into()),
    };
    let partition_order = bits.read_bits(4)? as usize;
    let partitions = 1usize << partition_order;
    if block_size & (partitions - 1) != 0 {
        return Err(ErrorKind::CorruptFrame.into());
    }
    let partition_samples = block_size / partitions;
    if partition_samples <= order {
        return Err(ErrorKind::CorruptFrame.into());
    }
    let mut written = 0usize;
    for partition in 0..partitions {
        let count = partition_samples - if partition == 0 { order } else { 0 };
        let parameter = bits.read_bits(parameter_bits)? as u8;
        if u32::from(parameter) == (1 << parameter_bits) - 1 {
            decode_escape(bits, count, output, order + written)?;
        } else {
            decode_rice(bits, count, parameter, output, order + written)?;
        }
        written = written.checked_add(count).ok_or(ErrorKind::CorruptFrame)?;
    }
    if written != block_size - order {
        return Err(ErrorKind::CorruptFrame.into());
    }
    Ok(())
}

fn decode_escape(
    bits: &mut BitReaderMsb<'_>,
    count: usize,
    output: &mut [i64],
    start: usize,
) -> Result<(), Error> {
    let width = bits.read_bits(5)? as u32;
    if width == 0 {
        output
            .get_mut(start..start + count)
            .ok_or(ErrorKind::CorruptFrame)?
            .fill(0);
        return Ok(());
    }
    let destination = output
        .get_mut(start..start + count)
        .ok_or(ErrorKind::CorruptFrame)?;
    for sample in destination {
        let residual = bits.read_signed(width)?;
        validate_residual(residual)?;
        *sample = residual;
    }
    Ok(())
}

fn decode_rice(
    bits: &mut BitReaderMsb<'_>,
    count: usize,
    parameter: u8,
    output: &mut [i64],
    start: usize,
) -> Result<(), Error> {
    let max_quotient = (FOLDED_LIMIT >> parameter) as u32;
    let destination = output
        .get_mut(start..start + count)
        .ok_or(ErrorKind::CorruptFrame)?;
    for sample in destination {
        let quotient = bits.read_unary_zeros(max_quotient)?;
        let remainder = bits.read_bits(u32::from(parameter))?;
        let folded = (u64::from(quotient) << parameter) | remainder;
        if folded > FOLDED_LIMIT {
            return Err(ErrorKind::CorruptFrame.into());
        }
        // Zigzag inverse: even values map to non-negative integers; odd
        // values map to their negative predecessor, without a branch.
        let residual = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
        // `folded <= FOLDED_LIMIT` already bounds the inverse to
        // |residual| < 2^31, so the range check is redundant on this path;
        // it is kept for debug builds and for the escape path below.
        debug_assert!(validate_residual(residual).is_ok());
        *sample = residual;
    }
    Ok(())
}

fn validate_residual(residual: i64) -> Result<(), Error> {
    if residual <= -(1i64 << 31) || residual >= (1i64 << 31) {
        return Err(ErrorKind::CorruptFrame.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_math_and_zero_escape() {
        // Method 0, partition order 0, Rice parameter 15 (escape), width 0.
        let mut bits = BitReaderMsb::new(&[0x03, 0xC0]);
        let mut values = [42, 42, 42, 42];
        decode_residuals(&mut bits, 4, 0, &mut values).unwrap();
        assert_eq!(values, [0; 4]);

        // The first partition contains block_size - order samples; a
        // predictor cannot consume every sample as warm-up.
        let mut invalid = BitReaderMsb::new(&[0]);
        assert_eq!(
            decode_residuals(&mut invalid, 1, 1, &mut [0])
                .unwrap_err()
                .kind,
            ErrorKind::CorruptFrame
        );
    }

    /// Packs most-significant-bit-first bits into bytes, zero-padding the end.
    fn pack(bits: &[bool]) -> Vec<u8> {
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, &bit) in bits.iter().enumerate() {
            if bit {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }
        bytes
    }

    /// Builds a single-partition method-0 residual block encoding `values`.
    fn rice_block(values: &[i64], parameter: u32) -> Vec<u8> {
        let mut bits = vec![false, false]; // coding method 0
        bits.extend([false; 4]); // partition order 0
        for i in (0..4).rev() {
            bits.push((parameter >> i) & 1 != 0);
        }
        for &value in values {
            let folded = if value >= 0 {
                (value as u64) << 1
            } else {
                ((-(value + 1)) as u64) << 1 | 1
            };
            bits.resize(bits.len() + (folded >> parameter) as usize, false);
            bits.push(true);
            for i in (0..parameter).rev() {
                bits.push((folded >> i) & 1 != 0);
            }
        }
        pack(&bits)
    }

    #[test]
    fn rice_decodes_across_parameters_and_long_unary_runs() {
        // With parameter 0 the larger values produce unary quotients that
        // cross the 64-bit register and exercise the multi-word unary path.
        let values = [0i64, 1, -1, 2, -2, 7, -7, 100, -100, 1000, -1000, 3, -3];
        for parameter in [0u32, 1, 3, 8, 14] {
            let bytes = rice_block(&values, parameter);
            let mut bits = BitReaderMsb::new(&bytes);
            let mut output = vec![0i64; values.len()];
            decode_residuals(&mut bits, values.len(), 0, &mut output).unwrap();
            assert_eq!(output, values, "parameter {parameter}");
        }
    }

    #[test]
    fn folded_values_share_one_signed_limit() {
        assert_eq!(validate_residual((1i64 << 31) - 1), Ok(()));
        assert_eq!(validate_residual(-((1i64 << 31) - 1)), Ok(()));
        assert_eq!(
            validate_residual(1i64 << 31).unwrap_err().kind,
            ErrorKind::CorruptFrame
        );
        assert_eq!(
            validate_residual(-(1i64 << 31)).unwrap_err().kind,
            ErrorKind::CorruptFrame
        );
    }
}
