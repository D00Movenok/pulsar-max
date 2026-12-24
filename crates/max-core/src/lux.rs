//! Ambient light sensor: parsing sysfs values and the HA publishing rule.

pub const SENSOR_NAME: &str = "ltr308als01";
/// Poll period of the daemon's sensor task.
pub const POLL_MS: u64 = 2_000;
/// An unchanged level is republished after this long.
pub const REPUBLISH_MS: i64 = 60_000;

/// strtod's numeric prefix (after leading white space) of a decimal sysfs value; None when
/// there is none. Decimal only: no inf / nan / hex forms, which sysfs never gives.
pub fn parse_prefix(s: &str) -> Option<f64> {
    let s = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let b = s.as_bytes();
    let digits = |mut i: usize| {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let int_end = digits(i);
    let mut mantissa = int_end > i;
    i = int_end;
    if b.get(i) == Some(&b'.') {
        let frac_end = digits(i + 1);
        mantissa |= frac_end > i + 1;
        i = frac_end;
    }
    if !mantissa {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let j = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        let exp_end = digits(j);
        if exp_end > j {
            i = exp_end;
        }
    }
    s[..i].parse().ok()
}

/// `input`, else `(raw + offset) * scale` (scale defaults to 1, offset to 0), never below zero.
pub fn lux(
    input: Option<f64>,
    raw: Option<f64>,
    scale: Option<f64>,
    offset: Option<f64>,
) -> Option<f32> {
    match input {
        Some(v) => Some(v.max(0.0) as f32),
        None => {
            raw.map(|raw| ((raw + offset.unwrap_or(0.0)) * scale.unwrap_or(1.0)).max(0.0) as f32)
        }
    }
}

/// pulsar's rule: the first reading, a change by more than max(1 lx, 10 %) of the last one, or
/// a minute after the last publish (pulsar v0.9.0, controller/logic.rs:683-688).
pub fn should_publish(lux: f32, last: Option<f32>, elapsed_ms: i64) -> bool {
    match last {
        None => true,
        Some(last) => (lux - last).abs() > (last * 0.1).max(1.0) || elapsed_ms > REPUBLISH_MS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_prefix_of_a_sysfs_value() {
        assert_eq!(parse_prefix("0.000000\n"), Some(0.0));
        assert_eq!(parse_prefix("  12.5\n"), Some(12.5));
        assert_eq!(parse_prefix("-3.25e1"), Some(-32.5));
        assert_eq!(parse_prefix("+7"), Some(7.0));
        assert_eq!(parse_prefix(""), None);
        assert_eq!(parse_prefix("lx\n"), None);
        assert_eq!(parse_prefix(".5"), Some(0.5));
    }

    #[test]
    fn lux_prefers_input_and_falls_back_to_raw_times_scale() {
        assert_eq!(lux(Some(12.5), Some(999.0), Some(0.01), None), Some(12.5));
        assert_eq!(lux(None, Some(1500.0), Some(0.5), Some(100.0)), Some(800.0));
        assert_eq!(lux(None, Some(1500.0), None, None), Some(1500.0));
        assert_eq!(lux(None, None, None, None), None);
        assert_eq!(lux(Some(-5.0), None, None, None), Some(0.0));
        assert_eq!(
            lux(None, Some(-5.0), Some(1.0), None),
            Some(0.0),
            "not below zero"
        );
    }

    #[test]
    fn the_first_reading_is_published_even_when_zero() {
        assert!(should_publish(0.0, None, 0));
    }

    #[test]
    fn a_change_by_more_than_one_lux_or_ten_percent_is_published() {
        assert!(!should_publish(105.0, Some(100.0), 1_000));
        assert!(should_publish(111.0, Some(100.0), 1_000));
        assert!(
            !should_publish(2.5, Some(2.0), 1_000),
            "0.5 lx of 2.0: within both limits"
        );
        assert!(
            should_publish(0.5, Some(2.0), 1_000),
            "1.5 lx of 2.0: more than one lux"
        );
    }

    #[test]
    fn the_same_value_is_republished_after_a_minute() {
        assert!(!should_publish(42.0, Some(42.0), 59_999));
        assert!(should_publish(42.0, Some(42.0), 60_001));
    }
}
