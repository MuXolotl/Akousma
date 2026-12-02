//! Sample comparison helpers shared by the benchmark and comparison tools.

/// Returns whether two buffers have equal length and bit-identical samples.
pub fn bit_identical(left: &[f32], right: &[f32]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.to_bits() == right.to_bits())
}

/// The largest absolute sample difference, or `None` when the lengths differ.
pub fn max_abs_diff(left: &[f32], right: &[f32]) -> Option<f32> {
    if left.len() != right.len() {
        return None;
    }
    Some(
        left.iter()
            .zip(right)
            .map(|(left, right)| (left - right).abs())
            .fold(0.0, f32::max),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_samples_and_lengths() {
        assert!(bit_identical(&[0.0, 1.0], &[0.0, 1.0]));
        assert!(!bit_identical(&[0.0], &[-0.0]));
        assert_eq!(max_abs_diff(&[1.0, -1.0], &[0.5, 1.0]), Some(2.0));
        assert_eq!(max_abs_diff(&[1.0], &[]), None);
    }
}
