//! Exact sums of finite i64 and binary64 inputs. Represent a float as
//! an integer times a power of two, with the smallest subnormal as unit.
//! Keep the common case inline and round once, after any division.
use super::NumericValue;

const INTEGER_SHIFT: u32 = 1074;
const FRACTION: u32 = 52;
const HIDDEN: u64 = 1 << FRACTION;

// The largest finite double has 2098 bits in subnormal units. Summing
// at most u64::MAX samples needs at most 64 more. Each signed i128 limb
// can accept u64::MAX contributions of 63 bits plus a carry without overflow.
const WIDTH: u32 = 63;
const MASK: u128 = (1 << WIDTH) - 1;
const LIMB_COUNT: usize = (2098 + 64_u32).div_ceil(WIDTH) as usize;
type Limbs = [i128; LIMB_COUNT];

#[derive(Clone)]
pub(super) enum Total {
    Integer(i128),
    Finite(i128, u32),
    Wide(Box<Limbs>),
    NonFinite(f64),
}

impl Total {
    #[inline]
    pub(super) fn add(&mut self, value: NumericValue) {
        if let (Self::Integer(sum), NumericValue::Int(n)) = (&mut *self, value) {
            *sum += i128::from(n);
            return;
        }
        if let Self::NonFinite(sum) = self {
            *sum += value.as_f64();
            return;
        }
        let (term, shift) = match value {
            NumericValue::Int(n) => (i128::from(n), INTEGER_SHIFT),
            NumericValue::Float(f) if !f.is_finite() => {
                *self = Self::NonFinite(f);
                return;
            }
            NumericValue::Float(f) => {
                let bits = f.to_bits();
                let exponent = ((bits >> FRACTION) & 0x7ff) as u32;
                let fraction = bits & (HIDDEN - 1);
                let magnitude = i128::from(if exponent == 0 {
                    fraction
                } else {
                    HIDDEN | fraction
                });
                (
                    if f.is_sign_negative() {
                        -magnitude
                    } else {
                        magnitude
                    },
                    exponent.saturating_sub(1),
                )
            }
        };
        let (sum, offset) = match self {
            Self::Integer(n) => (*n, INTEGER_SHIFT),
            Self::Finite(n, e) => (*n, *e),
            Self::Wide(limbs) => return add_wide(limbs, term, shift),
            Self::NonFinite(_) => unreachable!(),
        };
        if sum == 0 {
            *self = Self::Finite(term, shift);
        } else if term == 0 {
            *self = Self::Finite(sum, offset);
        } else if let Some(aligned) = combine(sum, offset, term, shift) {
            *self = Self::Finite(aligned, offset.min(shift));
        } else {
            let mut limbs = Box::new([0; LIMB_COUNT]);
            add_wide(&mut limbs, sum, offset);
            add_wide(&mut limbs, term, shift);
            *self = Self::Wide(limbs);
        }
    }

    pub(super) fn mean(&self, n: u64) -> NumericValue {
        if let Self::Integer(sum) = self {
            let count = i128::from(n);
            if sum % count == 0 {
                return NumericValue::Int((sum / count) as i64);
            }
        }
        NumericValue::Float(self.result(n))
    }

    pub(super) fn result(&self, divisor: u64) -> f64 {
        let (negative, magnitude, shift) = match *self {
            Self::Integer(n) => (n < 0, n.unsigned_abs(), INTEGER_SHIFT),
            Self::Finite(n, e) => (n < 0, n.unsigned_abs(), e),
            Self::Wide(ref limbs) => leading_bits(limbs),
            Self::NonFinite(f) => return f,
        };
        let value = ratio(magnitude, shift, divisor);
        if negative {
            -value
        } else {
            value
        }
    }
}

fn combine(a: i128, ea: u32, b: i128, eb: u32) -> Option<i128> {
    let (high, low) = if ea >= eb { (a, b) } else { (b, a) };
    let distance = ea.abs_diff(eb);
    // checked_shl checks only the shift count. Also check the sign and
    // every bit of the significand before committing this representation.
    let aligned = high.checked_shl(distance)?;
    if aligned >> distance != high {
        return None;
    }
    aligned.checked_add(low)
}

fn add_wide(limbs: &mut Limbs, value: i128, shift: u32) {
    let mut magnitude = value.unsigned_abs();
    let mut index = (shift / WIDTH) as usize;
    let mut offset = shift % WIDTH;
    while magnitude != 0 {
        let part = ((magnitude << offset) & MASK) as i128;
        limbs[index] += if value < 0 { -part } else { part };
        magnitude >>= WIDTH - offset;
        index += 1;
        offset = 0;
    }
}

/// Propagate carries, then keep the highest 128 bits and mark any lost
/// nonzero bits in the last one. Division by a 64-bit count needs only
/// 53 + 64 + 1 leading bits to distinguish every binary64 halfway case.
fn leading_bits(limbs: &Limbs) -> (bool, u128, u32) {
    let negative = limbs.iter().fold(0_i128, |carry, x| (carry + x) >> WIDTH) < 0;
    let mut digits = [0u64; LIMB_COUNT];
    let mut carry = 0;
    for (digit, &part) in digits.iter_mut().zip(limbs) {
        carry += if negative { -part } else { part };
        *digit = (carry as u128 & MASK) as u64;
        carry >>= WIDTH;
    }
    debug_assert_eq!(carry, 0);
    let mut high = 0u128;
    for (index, &part) in digits.iter().enumerate().rev() {
        let room = high.leading_zeros();
        if room < WIDTH {
            let skip = WIDTH - room;
            high = (high << room) | u128::from(part >> skip);
            if part & ((1 << skip) - 1) != 0 || digits[..index].iter().any(|&v| v != 0) {
                high |= 1;
            }
            return (negative, high, index as u32 * WIDTH + skip);
        }
        high = (high << WIDTH) | u128::from(part);
    }
    (negative, high, 0)
}

/// Round numerator * 2^(shift - 1074) / count to nearest, ties to even.
fn ratio(mut numerator: u128, shift: u32, count: u64) -> f64 {
    if numerator == 0 {
        return 0.0;
    }
    let mut denominator = u128::from(count);
    let mut exponent = numerator.ilog2() as i32 - denominator.ilog2() as i32;
    if exponent >= 0 {
        exponent -= i32::from(numerator < denominator << exponent);
    } else {
        exponent -= i32::from(numerator << -exponent < denominator);
    }
    // For subnormals the unit stays fixed. For normal numbers keep the
    // leading bit plus the 52 stored fraction bits.
    let unit = (shift as i32 + exponent - FRACTION as i32).max(0) as u32;
    if unit >= 2046 {
        return f64::INFINITY;
    }
    if shift >= unit {
        numerator <<= shift - unit;
    } else {
        denominator <<= unit - shift;
    }
    let significand = (numerator / denominator) as u64;
    let twice_remainder = (numerator % denominator) * 2;
    let up =
        twice_remainder > denominator || (twice_remainder == denominator && significand & 1 == 1);
    // The leading bit supplies the exponent bias. Rounding can carry
    // directly into the next exponent, including a result of infinity.
    f64::from_bits((u64::from(unit) << FRACTION) + significand + u64::from(up))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(values: &[f64]) -> Total {
        let mut sum = Total::Integer(0);
        for &v in values {
            sum.add(NumericValue::Float(v));
        }
        sum
    }

    #[test]
    fn wide_cancellation_recovers_the_smallest_subnormal() {
        let max = f64::MAX;
        let tiny = f64::from_bits(1);
        let mut inputs = [max, max, 1.0, tiny, -max, -1.0, -max];
        for _ in 0..inputs.len() {
            inputs.rotate_left(1);
            assert_eq!(total(&inputs).result(1), tiny);
            assert_eq!(total(&inputs.map(|v| -v)).result(1), -tiny);
        }
        assert_eq!(total(&[max, max]).result(1), f64::INFINITY);
        assert_eq!(total(&[max, max]).result(2), max);
        assert_eq!(total(&[max, -max, tiny]).result(2), 0.0);
        assert_eq!(total(&[max, -max, 3.0 * tiny]).result(2), 2.0 * tiny);
    }

    #[test]
    fn discarded_bits_resolve_a_tie_without_perturbing_an_exact_half() {
        let half = f64::EPSILON / 2.0;
        let tiny = f64::from_bits(1);
        for (residue, expected) in [(tiny, 1.0 + f64::EPSILON), (0.0, 1.0), (-tiny, 1.0)] {
            let values = [1.0, half, residue];
            assert_eq!(total(&values).result(1), expected);
            assert_eq!(total(&values.map(|v| -v)).result(1), -expected);
        }
        assert_eq!(
            total(&[1.0, 3.0 * half]).result(1),
            1.0 + 2.0 * f64::EPSILON
        );
    }

    #[test]
    fn wide_limb_capacity_covers_the_maximum_sample_count() {
        for v in [f64::MAX, -f64::MAX, f64::MIN_POSITIVE, f64::from_bits(1)] {
            let Total::Finite(n, shift) = total(&[v]) else {
                unreachable!()
            };
            let mut limbs = Box::new([0; LIMB_COUNT]);
            add_wide(&mut limbs, n, shift);
            for limb in limbs.iter_mut() {
                *limb *= i128::from(u64::MAX);
            }
            assert_eq!(Total::Wide(limbs).result(u64::MAX), v);
        }
    }

    #[test]
    fn ordinary_fractions_stay_inline_and_explicit_infinities_follow_ieee_rules() {
        let mut sum = total(&[0.125, -0.5]);
        sum.add(NumericValue::Int(i64::MAX));
        assert!(matches!(sum, Total::Finite(..)));
        assert_eq!(total(&[f64::INFINITY, -1.0]).result(2), f64::INFINITY);
        assert!(total(&[f64::INFINITY, f64::NEG_INFINITY])
            .result(1)
            .is_nan());
        assert!(total(&[f64::NAN, 1.0]).result(1).is_nan());
    }
}
