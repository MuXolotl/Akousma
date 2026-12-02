//! FLAC channel assignments and reconstruction into canonical audio planes.

use akousma_core::channel::ChannelMask;
use akousma_core::{Error, ErrorKind};

/// Canonical speaker mask for the independent-channel order defined by RFC
/// 9639, or an empty mask for an unsupported count.
#[must_use]
pub(crate) const fn default_mask(channels: u8) -> ChannelMask {
    match channels {
        1 => ChannelMask::MONO,
        2 => ChannelMask::STEREO,
        3 => ChannelMask::from_raw(0x0007),
        4 => ChannelMask::from_raw(0x0033),
        5 => ChannelMask::from_raw(0x0037),
        6 => ChannelMask::from_raw(0x003F),
        7 => ChannelMask::from_raw(0x070F),
        8 => ChannelMask::from_raw(0x063F),
        _ => ChannelMask::EMPTY,
    }
}

/// Applies FLAC's inter-channel decorrelation in place, leaving channels in
/// FLAC's stream order. The independent channel orders are already in the
/// ascending bit order used by `AudioBuf` for 1–8 channels. The caller checks
/// the reconstructed sample range while writing the output planes.
pub(crate) fn reconstruct(planes: &mut [Vec<i64>], assignment: u8) -> Result<(), Error> {
    if planes.is_empty() || planes.len() > 8 {
        return Err(ErrorKind::CorruptFrame.into());
    }
    let frames = planes[0].len();
    if planes.iter().any(|plane| plane.len() != frames) {
        return Err(ErrorKind::CorruptFrame.into());
    }
    match assignment {
        0..=7 if usize::from(assignment + 1) == planes.len() => {}
        8 if planes.len() == 2 => {
            let (left, side) = planes.split_at_mut(1);
            for (left, side) in left[0].iter().copied().zip(&mut side[0]) {
                *side = left - *side;
            }
        }
        9 if planes.len() == 2 => {
            let (left, right) = planes.split_at_mut(1);
            for (left, right) in left[0].iter_mut().zip(&right[0]) {
                *left += *right;
            }
        }
        10 if planes.len() == 2 => {
            let (mid, side) = planes.split_at_mut(1);
            for (mid, side) in mid[0].iter_mut().zip(&mut side[0]) {
                let doubled_mid = (*mid << 1) | (*side & 1);
                *mid = (doubled_mid + *side) >> 1;
                *side = (doubled_mid - *side) >> 1;
            }
        }
        _ => return Err(ErrorKind::CorruptFrame.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_default_order_is_not_vorbis_order() {
        let three = default_mask(3);
        assert_eq!(three.bits(), 0x7);
        assert_eq!(
            three.plane_index(akousma_core::ChannelPosition::FrontCenter),
            Some(2)
        );
        assert_eq!(default_mask(7).bits(), 0x070F);
    }

    #[test]
    fn reconstructs_all_stereo_assignments() {
        let mut independent = vec![vec![10], vec![-4]];
        reconstruct(&mut independent, 1).unwrap();
        assert_eq!(independent, [vec![10], vec![-4]]);

        let mut left_side = vec![vec![10], vec![4]];
        reconstruct(&mut left_side, 8).unwrap();
        assert_eq!(left_side, [vec![10], vec![6]]);

        let mut side_right = vec![vec![4], vec![6]];
        reconstruct(&mut side_right, 9).unwrap();
        assert_eq!(side_right, [vec![10], vec![6]]);

        let mut mid_side = vec![vec![4], vec![3]];
        reconstruct(&mut mid_side, 10).unwrap();
        assert_eq!(mid_side, [vec![6], vec![3]]);
    }

    #[test]
    fn thirty_two_bit_mid_side_preserves_33_bit_side() {
        let mut planes = vec![vec![-1], vec![(1i64 << 32) - 1]];
        reconstruct(&mut planes, 10).unwrap();
        assert_eq!(planes, [vec![i32::MAX as i64], vec![i32::MIN as i64]]);
    }
}
