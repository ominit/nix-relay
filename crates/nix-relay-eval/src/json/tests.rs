use super::{float, quote};
use crate::pos::Pos;

#[test]
fn float_boundaries() {
    for (number, expected) in [
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (1e-5, "1e-05"),
        (1e-4, "0.0001"),
        (1e14, "100000000000000.0"),
        (1e15, "1e+15"),
        (1e23, "9.999999999999999e+22"),
        (999_999_999_999_999.8, "999999999999999.7"),
        (f64::from_bits(1), "5e-324"),
        (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
        (f64::MAX, "1.7976931348623157e+308"),
        (f64::NAN, "null"),
        (f64::NEG_INFINITY, "null"),
    ] {
        assert_eq!(float::format(number), expected);
    }
}

#[test]
fn quote_controls_without_escaping_unicode() {
    let mut out = Vec::new();
    assert!(quote(&mut out, "é\n/\x0b\u{2028}".as_bytes(), Pos::NONE).is_ok());
    assert_eq!(out, "\"é\\n/\\u000b\u{2028}\"".as_bytes());
    assert!(quote(&mut out, b"\xff", Pos::NONE).is_err());
    assert!(quote(&mut out, b"\xe1\x80", Pos::NONE).is_err());
}
