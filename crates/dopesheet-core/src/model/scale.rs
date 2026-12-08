use crate::error::{CoreError, Result};

/// Scales an integer by the exact rational represented by `factor`, rounding ties away from zero.
/// The inputs are local offsets, so the origin never passes through floating point.
pub(super) fn scale_offset(origin: i128, offset: i128, factor: f64) -> Result<i128> {
    scale_magnitude(origin, offset.is_negative(), offset.unsigned_abs(), factor)
}

pub(super) fn scale_sum(origin: i128, a: i128, b: i128, factor: f64) -> Result<i128> {
    let (negative, magnitude) = add_signed(a, b.is_negative(), b.unsigned_abs())?;
    scale_magnitude(origin, negative, magnitude, factor)
}

fn scale_magnitude(origin: i128, negative: bool, magnitude: u128, factor: f64) -> Result<i128> {
    if !factor.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("time scale"));
    }
    let product = multiply(magnitude, factor.abs())?;
    let (negative, magnitude) = add_signed(origin, negative ^ factor.is_sign_negative(), product)?;
    if negative && magnitude == i128::MIN.unsigned_abs() {
        return Ok(i128::MIN);
    }
    let value = i128::try_from(magnitude).map_err(|_| CoreError::ArithmeticOverflow)?;
    Ok(if negative { -value } else { value })
}

fn add_signed(a: i128, b_negative: bool, b: u128) -> Result<(bool, u128)> {
    let a_negative = a.is_negative();
    let a = a.unsigned_abs();
    if a_negative == b_negative {
        Ok((
            a_negative,
            a.checked_add(b).ok_or(CoreError::ArithmeticOverflow)?,
        ))
    } else if a >= b {
        Ok((a_negative, a - b))
    } else {
        Ok((b_negative, b - a))
    }
}

fn multiply(magnitude: u128, factor: f64) -> Result<u128> {
    let bits = factor.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let significand = u128::from(if exponent == 0 {
        fraction
    } else {
        (1 << 52) | fraction
    });
    let shift = exponent.max(1) - 1023 - 52;
    // A 128-bit offset times a 53-bit significand fits in three 64-bit limbs.
    let low = u128::from(magnitude as u64) * significand;
    let high = (magnitude >> 64) * significand + (low >> 64);
    let limbs = [low as u64, high as u64, (high >> 64) as u64];
    let bit_len = if limbs[2] == 0 {
        128 - join(limbs[0], limbs[1]).leading_zeros()
    } else {
        192 - limbs[2].leading_zeros()
    };
    if bit_len == 0 {
        return Ok(0);
    }
    if bit_len as i32 + shift > 128 {
        return Err(CoreError::ArithmeticOverflow);
    }
    if shift >= 0 {
        return Ok(join(limbs[0], limbs[1]) << shift);
    }
    let right = shift.unsigned_abs();
    if right > bit_len {
        return Ok(0);
    }
    let word = |offset| limbs.get(offset).copied().unwrap_or(0);
    let shifted_word = |offset: u32| {
        let index = (offset / 64) as usize;
        let bits = offset % 64;
        if bits == 0 {
            word(index)
        } else {
            (word(index) >> bits) | (word(index + 1) << (64 - bits))
        }
    };
    let truncated = join(shifted_word(right), shifted_word(right + 64));
    let round_up = shifted_word(right - 1) & 1;
    truncated
        .checked_add(u128::from(round_up))
        .ok_or(CoreError::ArithmeticOverflow)
}

fn join(low: u64, high: u64) -> u128 {
    (u128::from(high) << 64) | u128::from(low)
}
