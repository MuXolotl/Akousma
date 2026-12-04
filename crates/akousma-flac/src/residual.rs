//! Partitioned Rice residuals (RFC 9639 §9.2.7).

use akousma_core::io::BitReaderMsb;
use akousma_core::{Error, ErrorKind};

const FOLDED_LIMIT: u64 = (1u64 << 32) - 2;

/// Look-ahead decoded per refill on the Rice fast path: the widest
/// [`BitReaderMsb::peek_padded`] window.
const WINDOW_BITS: u32 = BitReaderMsb::MAX_PEEK_BITS;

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
    let destination = output
        .get_mut(start..start + count)
        .ok_or(ErrorKind::CorruptFrame)?;
    let parameter = u32::from(parameter);
    let mut index = 0;
    while index < destination.len() {
        // Decode every code that lies wholly inside the next `available`
        // bits, then consume them with one skip. The zero padding that
        // `peek_padded` returns past the end of the input is never decoded.
        let available = bits.bits_remaining().min(u64::from(WINDOW_BITS)) as u32;
        let mut window = bits.peek_padded(WINDOW_BITS) << (64 - WINDOW_BITS);
        let mut used = 0;
        for sample in &mut destination[index..] {
            let quotient = window.leading_zeros();
            let length = quotient + 1 + parameter;
            if used + length > available {
                break;
            }
            // After the zeros come the terminating one and the remainder;
            // `length <= available <= 56` keeps every shift below 64.
            let remainder = ((window << quotient) >> (63 - parameter)) ^ (1 << parameter);
            *sample = unfold((u64::from(quotient) << parameter) | remainder)?;
            window <<= length;
            used += length;
            index += 1;
        }
        if used == 0 {
            // The code is longer than the window or runs past the end of
            // the input: the general path decodes it or reports the error.
            destination[index] = decode_rice_code(bits, parameter)?;
            index += 1;
        } else {
            bits.skip_bits(u64::from(used))?;
        }
    }
    Ok(())
}

/// Decodes one Rice code with the general bit reader calls.
fn decode_rice_code(bits: &mut BitReaderMsb<'_>, parameter: u32) -> Result<i64, Error> {
    let max_quotient = (FOLDED_LIMIT >> parameter) as u32;
    let quotient = bits.read_unary_zeros(max_quotient)?;
    let remainder = bits.read_bits(parameter)?;
    unfold((u64::from(quotient) << parameter) | remainder)
}

/// Maps a folded Rice value back to its signed residual.
#[inline]
fn unfold(folded: u64) -> Result<i64, Error> {
    if folded > FOLDED_LIMIT {
        return Err(ErrorKind::CorruptFrame.into());
    }
    // Zigzag inverse: even values map to non-negative integers; odd
    // values map to their negative predecessor, without a branch.
    let residual = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
    // `folded <= FOLDED_LIMIT` already bounds the inverse to
    // |residual| < 2^31, so the range check is redundant on this path;
    // it is kept for debug builds and for the escape path.
    debug_assert!(validate_residual(residual).is_ok());
    Ok(residual)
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

    /// Deterministic xorshift64* generator for the differential test.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, bound: u64) -> u64 {
            self.next() % bound
        }
    }

    /// Decodes `output.len()` codes one at a time with the general reader
    /// calls: the reference for the windowed path of `decode_rice`.
    fn decode_rice_reference(
        bits: &mut BitReaderMsb<'_>,
        parameter: u32,
        output: &mut [i64],
    ) -> Result<(), Error> {
        for sample in output {
            *sample = decode_rice_code(bits, parameter)?;
        }
        Ok(())
    }

    #[test]
    fn windowed_rice_matches_the_general_reader() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let (mut decoded, mut truncated, mut corrupt) = (0, 0, 0);
        for case in 0..6000u32 {
            let parameter = case % 31;
            let max_quotient = FOLDED_LIMIT >> parameter;
            let count = 1 + rng.below(200) as usize;
            // Random bits before the codes shift them against the window.
            let offset = rng.below(70) as usize;
            let mut stream: Vec<bool> = (0..offset).map(|_| rng.next() & 1 != 0).collect();
            for _ in 0..count {
                let quotient = match rng.below(200) {
                    // Quotients around the limit, for parameters where the
                    // run stays short enough to build.
                    0..=3 if max_quotient <= 5000 => max_quotient - 1 + rng.below(3),
                    0..=3 => rng.below(400),
                    // Codes longer than the window or crossing it.
                    4..=19 => rng.below(64),
                    _ => rng.below(4),
                };
                stream.resize(stream.len() + quotient as usize, false);
                stream.push(true);
                let remainder = rng.next() & ((1u64 << parameter) - 1);
                for i in (0..parameter).rev() {
                    stream.push((remainder >> i) & 1 != 0);
                }
            }
            // Trailing bits, then a limit that sometimes cuts a code short.
            let tail = rng.below(80) as usize;
            stream.extend((0..tail).map(|_| rng.next() & 1 != 0));
            let limit = match rng.below(4) {
                0 => offset + rng.below((stream.len() - offset) as u64 + 1) as usize,
                _ => stream.len(),
            };
            let bytes = pack(&stream);

            let mut fast = BitReaderMsb::with_bit_limit(&bytes, limit as u64);
            fast.skip_bits(offset as u64).unwrap();
            let mut reference = fast.clone();
            let mut fast_output = vec![0i64; count];
            let mut reference_output = vec![0i64; count];
            let fast_result = decode_rice(&mut fast, count, parameter as u8, &mut fast_output, 0);
            let reference_result =
                decode_rice_reference(&mut reference, parameter, &mut reference_output);
            match (fast_result, reference_result) {
                (Ok(()), Ok(())) => {
                    assert_eq!(fast_output, reference_output, "case {case}");
                    assert_eq!(fast.bit_position(), reference.bit_position(), "case {case}");
                    decoded += 1;
                }
                // A rejected frame is discarded, so only the kind must agree.
                (Err(fast), Err(reference)) => {
                    assert_eq!(fast.kind, reference.kind, "case {case}");
                    match reference.kind {
                        ErrorKind::UnexpectedEof => truncated += 1,
                        _ => corrupt += 1,
                    }
                }
                (fast, reference) => panic!("case {case}: {fast:?} against {reference:?}"),
            }
        }
        // Every outcome is exercised many times.
        assert!(
            decoded > 1000 && truncated > 300 && corrupt > 100,
            "{decoded} {truncated} {corrupt}"
        );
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
