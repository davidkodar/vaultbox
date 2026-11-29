//! Local, readable file dates without losing the provider's original timestamp.
fn epoch(value: &str) -> Option<libc::time_t> {
    if !value.is_ascii() || value.len() < 20 {
        return None;
    }
    for (index, expected) in [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')] {
        if value.as_bytes()[index] != expected {
            return None;
        }
    }
    let number = |start, end| {
        let part: &str = value.get(start..end)?;
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse::<i32>().ok()
    };
    let (year, month, day, hour, minute, second) = (
        number(0, 4)?,
        number(5, 7)?,
        number(8, 10)?,
        number(11, 13)?,
        number(14, 16)?,
        number(17, 19)?,
    );
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return None;
    }
    let mut zone = &value[19..];
    if let Some(fraction) = zone.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        zone = &fraction[digits..];
    }
    let offset = if zone == "Z" {
        0
    } else {
        let bytes = zone.as_bytes();
        if bytes.len() != 6 || !matches!(bytes[0], b'+' | b'-') || bytes[3] != b':' {
            return None;
        }
        if !zone[1..3]
            .bytes()
            .chain(zone[4..6].bytes())
            .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let hours = zone[1..3].parse::<i64>().ok()?;
        let minutes = zone[4..6].parse::<i64>().ok()?;
        if !(0..24).contains(&hours) || !(0..60).contains(&minutes) {
            return None;
        }
        (hours * 3600 + minutes * 60) * if bytes[0] == b'-' { -1 } else { 1 }
    };
    // timegm normalizes invalid dates. Compare its owned buffer afterward so
    // e.g. February 30 is left as reported rather than silently moved to March.
    unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        time.tm_year = year - 1900;
        time.tm_mon = month - 1;
        time.tm_mday = day;
        time.tm_hour = hour;
        time.tm_min = minute;
        time.tm_sec = second;
        let utc = libc::timegm(&mut time);
        if (
            time.tm_year,
            time.tm_mon,
            time.tm_mday,
            time.tm_hour,
            time.tm_min,
            time.tm_sec,
        ) != (year - 1900, month - 1, day, hour, minute, second)
        {
            return None;
        }
        utc.checked_sub(offset)
    }
}

pub fn display(value: &str) -> (String, String) {
    let Some(epoch) = epoch(value) else {
        return (
            if value.is_empty() {
                "Not reported".into()
            } else {
                value.into()
            },
            value.into(),
        );
    };
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&epoch, &mut local).is_null() {
            return (value.into(), value.into());
        }
        let months = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let text = format!(
            "{} {} {}, {:02}:{:02}",
            local.tm_mday,
            months[local.tm_mon as usize],
            local.tm_year + 1900,
            local.tm_hour,
            local.tm_min
        );
        let mut buffer = [0 as libc::c_char; 96];
        let full = if libc::strftime(
            buffer.as_mut_ptr(),
            buffer.len(),
            c"%Y-%m-%d %H:%M:%S %Z (%z)".as_ptr(),
            &local,
        ) > 0
        {
            std::ffi::CStr::from_ptr(buffer.as_ptr())
                .to_string_lossy()
                .into_owned()
        } else {
            text.clone()
        };
        (
            text,
            format!("Local time: {full}\nReported timestamp: {value}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets_and_fractional_seconds_preserve_the_instant() {
        assert_eq!(epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(epoch("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(epoch("1969-12-31T19:00:00-05:00"), Some(0));
        assert_eq!(
            display("2026-11-23T22:38:15.123+01:00").0,
            display("2026-11-23T21:38:15Z").0
        );
        assert!(
            display("2026-11-23T22:38:15.123+01:00")
                .1
                .contains("2026-11-23T22:38:15.123+01:00")
        );
    }
    #[test]
    fn malformed_dates_remain_visible_without_guessing() {
        for value in [
            "unknown",
            "2026-02-30T12:00:00Z",
            "2026-11-23T12:00:00",
            "2026-11-23T12:00:00+24:00",
            "2026-11-23T12:00:00.Z",
            "2026-11-23T12:00:00++1:00",
        ] {
            assert!(epoch(value).is_none());
            assert_eq!(display(value).0, value);
        }
        assert_eq!(display("").0, "Not reported");
    }
}
