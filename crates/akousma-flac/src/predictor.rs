//! FIXED and LPC predictors.

use akousma_core::{Error, ErrorKind};

/// Reconstructs samples after a FIXED predictor's warm-up and Rice residuals.
pub(crate) fn restore_fixed(samples: &mut [i64], order: usize) -> Result<(), Error> {
    if order > 4 || order > samples.len() {
        return Err(ErrorKind::CorruptFrame.into());
    }
    for index in order..samples.len() {
        // Corrupt input can push window values close to the i64 limits, so
        // the prediction is formed in i128 (15 * 2^63 always fits there) and
        // rejected when it leaves i64. Valid streams stay far below either
        // limit and produce the same values as plain i64 arithmetic.
        let prediction = match order {
            0 => 0i128,
            1 => i128::from(samples[index - 1]),
            2 => i128::from(samples[index - 1]) * 2 - i128::from(samples[index - 2]),
            3 => {
                i128::from(samples[index - 1]) * 3 - i128::from(samples[index - 2]) * 3
                    + i128::from(samples[index - 3])
            }
            4 => {
                i128::from(samples[index - 1]) * 4 - i128::from(samples[index - 2]) * 6
                    + i128::from(samples[index - 3]) * 4
                    - i128::from(samples[index - 4])
            }
            _ => return Err(ErrorKind::CorruptFrame.into()),
        };
        let prediction = i64::try_from(prediction).map_err(|_| ErrorKind::CorruptFrame)?;
        samples[index] = prediction
            .checked_add(samples[index])
            .ok_or(ErrorKind::CorruptFrame)?;
    }
    Ok(())
}

/// Reconstructs an LPC subframe using a const-sized tap kernel. The order is
/// selected once per subframe and rounded up to one of the supported widths.
pub(crate) fn restore_lpc(
    samples: &mut [i64],
    order: usize,
    coefficients: &[i32; 32],
    shift: i8,
) -> Result<(), Error> {
    if order == 0 || order > 32 || order > samples.len() {
        return Err(ErrorKind::CorruptFrame.into());
    }
    match order {
        1..=4 => restore_lpc_kernel::<4>(samples, order, coefficients, shift),
        5..=8 => restore_lpc_kernel::<8>(samples, order, coefficients, shift),
        9..=12 => restore_lpc_kernel::<12>(samples, order, coefficients, shift),
        13..=16 => restore_lpc_kernel::<16>(samples, order, coefficients, shift),
        _ => restore_lpc_kernel::<32>(samples, order, coefficients, shift),
    }
}

/// Magnitude bound that keeps every LPC partial sum inside `i64`. Coefficients
/// are at most 15-bit signed (`|c| <= 2^14`) and the order is at most 32, so
/// while every window sample stays below `2^43` the dot product is bounded by
/// `32 * 2^14 * 2^43 = 2^62`. Under that bound wrapping arithmetic is exact and
/// matches the checked path bit for bit; a sample that leaves the bound moves
/// the rest of the subframe to the checked kernel.
const LPC_FAST_BOUND: u64 = 1 << 43;

fn restore_lpc_kernel<const N: usize>(
    samples: &mut [i64],
    order: usize,
    coefficients: &[i32; 32],
    shift: i8,
) -> Result<(), Error> {
    // A negative shift widens the sum through `i128` and is handled only by the
    // checked kernel. The fast kernel also needs every warm-up sample in bound.
    if shift >= 0
        && samples[..order]
            .iter()
            .all(|&s| s.unsigned_abs() < LPC_FAST_BOUND)
    {
        restore_lpc_fast::<N>(samples, order, coefficients, u32::from(shift as u8))
    } else {
        restore_lpc_checked::<N>(samples, order, coefficients, shift, order)
    }
}

/// Dot-product kernel for in-bound samples: wrapping multiply and accumulate
/// are exact here (see [`LPC_FAST_BOUND`]), so the per-tap overflow checks of
/// the checked kernel are unnecessary. Falls back to the checked kernel for the
/// remainder of the subframe as soon as a restored sample leaves the bound.
fn restore_lpc_fast<const N: usize>(
    samples: &mut [i64],
    order: usize,
    coefficients: &[i32; 32],
    shift: u32,
) -> Result<(), Error> {
    // Reversed taps padded with zeros to the constant width `N`. The dot
    // product then has a compile-time length, so the compiler unrolls it and
    // schedules the independent products with several accumulators instead of
    // a serial chain; taps past the order are zero and add nothing.
    let mut taps = [0i64; N];
    for j in 0..order {
        taps[N - 1 - j] = i64::from(coefficients[j]);
    }
    // The constant-width window needs `N` previous samples, so reach `N` with
    // a shorter order-width window first.
    let prefill = N.min(samples.len());
    for index in order..prefill {
        let window = &samples[index - order..index];
        let mut sum = 0i64;
        for (&coefficient, &sample) in taps[N - order..N].iter().zip(window.iter()) {
            sum = sum.wrapping_add(coefficient.wrapping_mul(sample));
        }
        // |sum >> shift| <= 2^62 and |residual| < 2^31, so this add cannot
        // overflow; wrapping is exact and matches the checked path.
        let restored = (sum >> shift).wrapping_add(samples[index]);
        samples[index] = restored;
        if restored.unsigned_abs() >= LPC_FAST_BOUND {
            return restore_lpc_checked::<N>(samples, order, coefficients, shift as i8, index + 1);
        }
    }
    for index in N..samples.len() {
        let window = &samples[index - N..index];
        let mut sum = 0i64;
        for (&coefficient, &sample) in taps.iter().zip(window.iter()) {
            sum = sum.wrapping_add(coefficient.wrapping_mul(sample));
        }
        // |sum >> shift| <= 2^62 and |residual| < 2^31, so this add cannot
        // overflow; wrapping is exact and matches the checked path.
        let restored = (sum >> shift).wrapping_add(samples[index]);
        samples[index] = restored;
        if restored.unsigned_abs() >= LPC_FAST_BOUND {
            return restore_lpc_checked::<N>(samples, order, coefficients, shift as i8, index + 1);
        }
    }
    Ok(())
}

/// Reference kernel with per-tap overflow checks, used for negative shifts and
/// for samples outside [`LPC_FAST_BOUND`]. `start` resumes after a prefix that
/// the fast kernel already restored.
fn restore_lpc_checked<const N: usize>(
    samples: &mut [i64],
    order: usize,
    coefficients: &[i32; 32],
    shift: i8,
    start: usize,
) -> Result<(), Error> {
    let taps = N.min(order);
    for index in start..samples.len() {
        let mut sum = 0i64;
        for tap in 0..taps {
            let sample = samples[index - tap - 1];
            // The product is checked separately: the window can hold values
            // that left the fast kernel's bound, and a wrapped product would
            // corrupt the sum instead of rejecting the frame.
            let product = i64::from(coefficients[tap])
                .checked_mul(sample)
                .ok_or(ErrorKind::CorruptFrame)?;
            sum = sum.checked_add(product).ok_or(ErrorKind::CorruptFrame)?;
        }
        let prediction = if shift >= 0 {
            sum >> u32::from(shift as u8)
        } else {
            let shifted = i128::from(sum) << u32::from(shift.unsigned_abs());
            i64::try_from(shifted).map_err(|_| ErrorKind::CorruptFrame)?
        };
        samples[index] = prediction
            .checked_add(samples[index])
            .ok_or(ErrorKind::CorruptFrame)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_predictor_orders_zero_through_four() {
        let mut order0 = [1, -1, 2, -2];
        restore_fixed(&mut order0, 0).unwrap();
        assert_eq!(order0, [1, -1, 2, -2]);

        let mut order1 = [3, 1, 1, -1];
        restore_fixed(&mut order1, 1).unwrap();
        assert_eq!(order1, [3, 4, 5, 4]);

        let mut order2 = [1, 3, 1, 1];
        restore_fixed(&mut order2, 2).unwrap();
        assert_eq!(order2, [1, 3, 6, 10]);

        let mut order3 = [1, 2, 3, 1, 1];
        restore_fixed(&mut order3, 3).unwrap();
        assert_eq!(order3, [1, 2, 3, 5, 9]);

        let mut order4 = [1, 2, 3, 4, 0, 0];
        restore_fixed(&mut order4, 4).unwrap();
        assert_eq!(order4, [1, 2, 3, 4, 5, 6]);
    }

    /// Independent always-checked LPC reference (the original kernel).
    fn reference_lpc(
        samples: &mut [i64],
        order: usize,
        coefficients: &[i32; 32],
        shift: i8,
    ) -> Result<(), Error> {
        for index in order..samples.len() {
            let mut sum = 0i64;
            for tap in 0..order {
                sum = sum
                    .checked_add(i64::from(coefficients[tap]) * samples[index - tap - 1])
                    .ok_or(ErrorKind::CorruptFrame)?;
            }
            let prediction = if shift >= 0 {
                sum >> u32::from(shift as u8)
            } else {
                let shifted = i128::from(sum) << u32::from(shift.unsigned_abs());
                i64::try_from(shifted).map_err(|_| ErrorKind::CorruptFrame)?
            };
            samples[index] = prediction
                .checked_add(samples[index])
                .ok_or(ErrorKind::CorruptFrame)?;
        }
        Ok(())
    }

    fn compare_lpc(samples: &[i64], order: usize, coefficients: &[i32; 32], shift: i8) {
        let mut fast = samples.to_vec();
        let mut reference = samples.to_vec();
        let got = restore_lpc(&mut fast, order, coefficients, shift);
        let want = reference_lpc(&mut reference, order, coefficients, shift);
        assert_eq!(got.is_ok(), want.is_ok(), "order {order} shift {shift}");
        if got.is_ok() {
            assert_eq!(fast, reference, "order {order} shift {shift}");
        }
    }

    #[test]
    fn lpc_fast_kernel_matches_checked_reference() {
        // Contracting predictors (sum |coeff| <= 2^shift) keep samples bounded,
        // so every order on the fast kernel can be compared to the checked
        // reference without overflow. Values stay far below the fast bound.
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for order in 1..=32usize {
            let mut coefficients = [0i32; 32];
            for coefficient in coefficients.iter_mut().take(order) {
                *coefficient = ((next() % 33) as i32) - 16;
            }
            let mut samples = Vec::new();
            for _ in 0..order + 64 {
                samples.push((next() % 8192) as i64 - 4096);
            }
            // sum |coeff| <= 32 * 16 = 512 = 2^9, so these shifts never expand.
            for shift in [9i8, 12, 15] {
                compare_lpc(&samples, order, &coefficients, shift);
            }
        }
        // Shift 0 with an identity predictor is the common stable case.
        let mut identity = [0i32; 32];
        identity[0] = 1;
        let samples: Vec<i64> = (0..96).map(|i| (i * 37) % 2048 - 1024).collect();
        compare_lpc(&samples, 1, &identity, 0);
    }

    #[test]
    fn lpc_fast_kernel_falls_back_when_samples_leave_the_bound() {
        // Warm-up just below the bound; a large residual pushes the first
        // restored sample over it, switching the tail to the checked kernel.
        let mut coefficients = [0i32; 32];
        coefficients[0] = 1;
        let mut samples = vec![(1i64 << 43) - 1, 1i64 << 31];
        samples.resize(samples.len() + 32, 7);
        compare_lpc(&samples, 1, &coefficients, 0);

        // Warm-up already above the bound uses the checked kernel throughout.
        let mut above = vec![1i64 << 44, 3, -5, 9, 11];
        compare_lpc(&above, 1, &coefficients, 0);
        above[0] = -(1i64 << 44);
        compare_lpc(&above, 1, &coefficients, 0);

        // Negative shift always uses the checked kernel.
        let negative = vec![1i64 << 40, 2, 3, 4];
        compare_lpc(&negative, 1, &coefficients, -3);
    }

    #[test]
    fn lpc_coefficient_order_and_negative_shift() {
        let mut coefficients = [0; 32];
        coefficients[0] = 1;
        coefficients[1] = 1;
        let mut samples = [2, 3, 0, 0, 0];
        restore_lpc(&mut samples, 2, &coefficients, 0).unwrap();
        assert_eq!(samples, [2, 3, 5, 8, 13]);

        let mut doubled = [1, 0];
        let mut coefficients = [0; 32];
        coefficients[0] = 1;
        restore_lpc(&mut doubled, 1, &coefficients, -1).unwrap();
        assert_eq!(doubled, [1, 2]);
    }

    #[test]
    fn checked_kernels_reject_oversized_windows() {
        // A crafted frame can restore a sample past the fast bound and hand
        // the checked kernels window values near the i64 limits. The tap
        // products must reject instead of panicking (debug) or wrapping
        // (release); valid streams never reach these paths.
        let mut coefficients = [0i32; 32];
        coefficients[0] = 1 << 14;
        let mut lpc = vec![1i64 << 50; 40];
        assert_eq!(
            restore_lpc(&mut lpc, 1, &coefficients, 0).unwrap_err().kind,
            ErrorKind::CorruptFrame
        );

        // A negative shift reaches the checked kernel on every sample.
        let mut negative = vec![1i64 << 50; 8];
        assert!(restore_lpc(&mut negative, 1, &coefficients, -3).is_err());

        // FIXED predictions form in i128 and reject results that leave i64;
        // adversarial signs make the 2/3/4/6-coefficient arms overflow i64.
        let mut fixed = vec![1i64 << 62, -(1i64 << 62), 7, 7, 7, 7];
        assert!(restore_fixed(&mut fixed, 2).is_err());
        let mut fixed4 = vec![
            1i64 << 62,
            -(1i64 << 62),
            1i64 << 62,
            -(1i64 << 62),
            7,
            7,
            7,
            7,
        ];
        assert!(restore_fixed(&mut fixed4, 4).is_err());
    }
}
