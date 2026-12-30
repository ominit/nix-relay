use std::sync::LazyLock;

struct Power {
    mantissa: u128,
    binary: i32,
    decimal: i32,
}

impl Power {
    fn new(decimal: i32) -> Self {
        let mut mantissa = 1_u128 << 120;
        let mut binary = -120;
        for _ in 0..decimal.unsigned_abs() {
            if decimal < 0 {
                mantissa /= 10;
                while mantissa < 1 << 120 {
                    mantissa <<= 1;
                    binary -= 1;
                }
            } else {
                mantissa *= 10;
                while mantissa >= 1 << 121 {
                    mantissa >>= 1;
                    binary += 1;
                }
            }
        }
        Self {
            mantissa: (mantissa + (1 << 56)) >> 57,
            binary: binary + 57,
            decimal,
        }
    }
}

static POWERS: LazyLock<Vec<Power>> =
    LazyLock::new(|| (-300..=324).step_by(8).map(Power::new).collect());

fn grisu2(number: f64) -> (u128, i32) {
    let bits = number.to_bits();
    let exponent = i32::try_from(bits >> 52).unwrap_or_default();
    let fraction = bits & ((1 << 52) - 1);
    let significand = fraction | (u64::from(exponent != 0) << 52);
    let shift = significand.leading_zeros();
    let binary = exponent.max(1) - 1075 - i32::try_from(shift).unwrap_or_default();
    let center = u128::from(significand << shift);
    let half_ulp = 1_u128 << (shift - 1);
    let lower = if fraction == 0 && exponent > 1 {
        half_ulp / 2
    } else {
        half_ulp
    };
    let index = POWERS.partition_point(|p| p.binary + binary + 64 < -60);
    let Some(power) = POWERS.get(index) else {
        return (0, 0);
    };
    let scale = |n: u128| -> u128 { (n * power.mantissa + (1_u128 << 63)) >> 64 };
    let mut low = scale(center - lower) + 1;
    let mut high = scale(center + half_ulp) - 1;
    let mut target = scale(center);
    let unit = 1_u128 << -(binary + power.binary + 64);
    let places = (high / unit).ilog10();
    let mut step = unit * 10_u128.pow(places);
    let mut decimal = i32::try_from(places).unwrap_or_default() - power.decimal;
    loop {
        let candidate = high / step * step;
        if candidate >= low {
            let nearest = (target + step / 2) / step;
            return (nearest.clamp(low.div_ceil(step), high / step), decimal);
        }
        decimal -= 1;
        if step > unit {
            step /= 10;
        } else {
            low *= 10;
            high *= 10;
            target *= 10;
        }
    }
}

pub(super) fn format(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_owned();
    }
    if number == 0.0 {
        return format!("{number:.1}");
    }
    let (digits, power) = grisu2(number.abs());
    let mut text = digits.to_string();
    let exponent = power + i32::try_from(text.len()).unwrap_or_default() - 1;
    if !(-4..15).contains(&exponent) {
        if text.len() > 1 {
            text.insert(1, '.');
        }
        text.push_str(&format!("e{exponent:+03}"));
    } else if power >= 0 {
        text.extend((0..power).map(|_| '0'));
        text.push_str(".0");
    } else if exponent < 0 {
        text = format!(
            "0.{:0>width$}{text}",
            "",
            width = usize::try_from(-1 - exponent).unwrap_or_default()
        );
    } else {
        text.insert(usize::try_from(exponent + 1).unwrap_or_default(), '.');
    }
    if number.is_sign_negative() {
        text.insert(0, '-');
    }
    text
}
