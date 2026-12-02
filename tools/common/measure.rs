//! Small measurement primitives shared by standalone comparison tools.

use std::time::{Duration, Instant};

/// Runs an operation and returns its result and elapsed wall-clock time.
pub fn time<T>(operation: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let result = operation();
    (result, start.elapsed())
}

/// Returns the middle value after sorting the timings in place.
pub fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(values[values.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_sorts_values_and_selects_the_middle() {
        let mut values = [7.0, 1.0, 4.0];
        assert_eq!(median(&mut values), Some(4.0));
        assert_eq!(values, [1.0, 4.0, 7.0]);
        assert_eq!(median(&mut []), None);
    }

    #[test]
    fn time_returns_the_operation_result() {
        let (result, elapsed) = time(|| 42);
        assert_eq!(result, 42);
        assert!(elapsed >= Duration::ZERO);
    }
}
