//! 符号なしの多倍長の整数（Python の `int` のうち、`statistics.pstdev` の正確な計算が使う演算だけ）。
//!
//! Python の `statistics.pstdev` は、小数を分数（`float.as_integer_ratio()`）に直して分散を**正確に**出し、その平方根を
//! 正しく丸める（[`super::pymath::pstdev`]）。分子と分母は数百〜数千ビットになりうるので、`u128` では足りない。
//! 使う演算は、足す・引く・掛ける・ずらす・比べる・割った商・桁の長さだけなので、crate を足さずにここで書いた
//! （`num-bigint` は Cargo.lock に間接の依存として入っているが、版の出た日を手元で確かめられなかった。HANDBACK の
//! 「決めたこと」）。
//!
//! 速さは気にしていない（予測 1 回に数回、数百ビットの数で呼ぶだけ）。割り算は 1 ビットずつ引いていく。

use std::cmp::Ordering;

/// 符号なしの多倍長の整数。下の桁から 64 ビットずつ持ち、上の 0 の桁は持たない（0 は空）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BigUint {
    limbs: Vec<u64>,
}

impl BigUint {
    /// 0。
    pub fn zero() -> Self {
        Self::default()
    }

    /// `u128` から。
    pub fn from_u128(value: u128) -> Self {
        Self {
            limbs: vec![value as u64, (value >> 64) as u64],
        }
        .trimmed()
    }

    /// 上の 0 の桁を落とす（同じ値の表し方を 1 つにする。比べ方と `==` がこれに頼る）。
    fn trimmed(mut self) -> Self {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        self
    }

    /// 0 か。
    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    /// 2 進の桁の数（Python の `int.bit_length()`。0 は 0）。
    pub fn bit_length(&self) -> u64 {
        match self.limbs.last() {
            None => 0,
            Some(top) => (self.limbs.len() as u64 - 1) * 64 + u64::from(64 - top.leading_zeros()),
        }
    }

    /// `self + other`。
    pub fn plus(&self, other: &Self) -> Self {
        let (long, short) = if self.limbs.len() >= other.limbs.len() {
            (self, other)
        } else {
            (other, self)
        };
        let mut limbs = Vec::with_capacity(long.limbs.len() + 1);
        let mut carry = false;
        for (i, &a) in long.limbs.iter().enumerate() {
            let b = short.limbs.get(i).copied().unwrap_or(0);
            let (sum, first) = a.overflowing_add(b);
            let (sum, second) = sum.overflowing_add(u64::from(carry));
            limbs.push(sum);
            carry = first || second;
        }
        if carry {
            limbs.push(1);
        }
        Self { limbs }.trimmed()
    }

    /// `self - other`（`other` のほうが大きければ `None`）。
    pub fn minus(&self, other: &Self) -> Option<Self> {
        if *self < *other {
            return None;
        }
        let mut limbs = Vec::with_capacity(self.limbs.len());
        let mut borrow = false;
        for (i, &a) in self.limbs.iter().enumerate() {
            let b = other.limbs.get(i).copied().unwrap_or(0);
            let (diff, first) = a.overflowing_sub(b);
            let (diff, second) = diff.overflowing_sub(u64::from(borrow));
            limbs.push(diff);
            borrow = first || second;
        }
        Some(Self { limbs }.trimmed())
    }

    /// `self * other`（筆算）。
    pub fn times(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut limbs = vec![0u64; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &b) in other.limbs.iter().enumerate() {
                // 桁 + 積 + 繰り上がり は (2^64-1) + (2^64-1)^2 + (2^64-1) = 2^128 - 1 に収まる。
                let current = u128::from(limbs[i + j]) + u128::from(a) * u128::from(b) + carry;
                limbs[i + j] = current as u64;
                carry = current >> 64;
            }
            limbs[i + other.limbs.len()] = carry as u64;
        }
        Self { limbs }.trimmed()
    }

    /// `self << bits`。
    pub fn shifted_left(&self, bits: u64) -> Self {
        if self.is_zero() {
            return Self::zero();
        }
        let words = (bits / 64) as usize;
        let rest = (bits % 64) as u32;
        let mut limbs = vec![0u64; words];
        if rest == 0 {
            limbs.extend_from_slice(&self.limbs);
        } else {
            let mut carry = 0u64;
            for &limb in &self.limbs {
                limbs.push((limb << rest) | carry);
                carry = limb >> (64 - rest);
            }
            limbs.push(carry);
        }
        Self { limbs }.trimmed()
    }

    /// `self >> bits`。
    pub fn shifted_right(&self, bits: u64) -> Self {
        let words = (bits / 64) as usize;
        if words >= self.limbs.len() {
            return Self::zero();
        }
        let rest = (bits % 64) as u32;
        let source = &self.limbs[words..];
        let limbs = if rest == 0 {
            source.to_vec()
        } else {
            source
                .iter()
                .enumerate()
                .map(|(i, &limb)| {
                    let high = source.get(i + 1).map_or(0, |&next| next << (64 - rest));
                    (limb >> rest) | high
                })
                .collect()
        };
        Self { limbs }.trimmed()
    }

    /// `self // divisor`（Python の `//`。`divisor` が 0 なら 0 を返す。呼ぶ側は 0 で割らない）。
    pub fn div_floor(&self, divisor: &Self) -> Self {
        if divisor.is_zero() || *self < *divisor {
            return Self::zero();
        }
        let shift = self.bit_length() - divisor.bit_length();
        let mut remainder = self.clone();
        let mut shifted = divisor.shifted_left(shift);
        let mut quotient = vec![0u64; (shift / 64) as usize + 1];
        for bit in (0..=shift).rev() {
            if let Some(rest) = remainder.minus(&shifted) {
                remainder = rest;
                quotient[(bit / 64) as usize] |= 1u64 << (bit % 64);
            }
            shifted = shifted.shifted_right(1);
        }
        Self { limbs: quotient }.trimmed()
    }

    /// `u128` に収まれば、その値。
    pub fn to_u128(&self) -> Option<u128> {
        match self.limbs.as_slice() {
            [] => Some(0),
            [low] => Some(u128::from(*low)),
            [low, high] => Some(u128::from(*low) | (u128::from(*high) << 64)),
            _ => None,
        }
    }
}

impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
        // 上の 0 の桁を持たないので、桁の数が多いほうが大きい。同じなら上の桁から比べる。
        self.limbs
            .len()
            .cmp(&other.limbs.len())
            .then_with(|| self.limbs.iter().rev().cmp(other.limbs.iter().rev()))
    }
}

impl PartialOrd for BigUint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(value: u128) -> BigUint {
        BigUint::from_u128(value)
    }

    /// 128 ビットに収まる数で、u128 の計算と同じ答えになること（繰り上がり・繰り下がり・桁をまたぐずらし）。
    #[test]
    fn arithmetic_matches_u128() {
        let samples = [
            0u128,
            1,
            2,
            3,
            u128::from(u64::MAX),
            u128::from(u64::MAX) + 1,
            0x1234_5678_9abc_def0_1122_3344_5566_7788,
            1 << 100,
            (1 << 64) - 3,
        ];
        for &a in &samples {
            for &b in &samples {
                if let Some(sum) = a.checked_add(b) {
                    assert_eq!(big(a).plus(&big(b)), big(sum), "{a} + {b}");
                }
                if a >= b {
                    assert_eq!(big(a).minus(&big(b)), Some(big(a - b)), "{a} - {b}");
                } else {
                    assert_eq!(big(a).minus(&big(b)), None, "{a} - {b}");
                }
                if let Some(product) = a.checked_mul(b) {
                    assert_eq!(big(a).times(&big(b)), big(product), "{a} * {b}");
                }
                if b != 0 {
                    assert_eq!(big(a).div_floor(&big(b)), big(a / b), "{a} // {b}");
                }
                assert_eq!(big(a).cmp(&big(b)), a.cmp(&b), "{a} <=> {b}");
            }
            for shift in [0u64, 1, 5, 63, 64, 65, 100] {
                if shift < 128 && a.leading_zeros() as u64 >= shift {
                    assert_eq!(
                        big(a).shifted_left(shift),
                        big(a << shift),
                        "{a} << {shift}"
                    );
                }
                if shift < 128 {
                    assert_eq!(
                        big(a).shifted_right(shift),
                        big(a >> shift),
                        "{a} >> {shift}"
                    );
                }
            }
            assert_eq!(big(a).bit_length(), u64::from(128 - a.leading_zeros()));
            assert_eq!(big(a).to_u128(), Some(a));
        }
    }

    /// 128 ビットを超える数: (2^200 + 12345) を 2^70 + 1 で割った商と、掛け戻し・ずらしの往復。
    #[test]
    fn wide_numbers_round_trip() {
        let wide = big(1).shifted_left(200).plus(&big(12345));
        assert_eq!(wide.bit_length(), 201);
        assert_eq!(wide.to_u128(), None);
        let divisor = big((1 << 70) + 1);
        let quotient = wide.div_floor(&divisor);
        let back = quotient.times(&divisor);
        let remainder = wide.minus(&back).unwrap();
        assert!(remainder < divisor);
        assert_eq!(wide.shifted_left(77).shifted_right(77), wide);
        assert_eq!(wide.shifted_right(201), BigUint::zero());
        assert!(BigUint::zero().is_zero());
        assert_eq!(BigUint::zero().bit_length(), 0);
        // 掛け算の繰り上がりが一番上の桁まで届くもの（(2^128 - 1)^2）。
        let all_ones = big(u128::MAX);
        let square = all_ones.times(&all_ones);
        assert_eq!(square.bit_length(), 256);
        assert_eq!(square.div_floor(&all_ones), all_ones);
    }
}
