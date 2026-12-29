//! Times on the Routines screens, in this phone's own time zone.

/// "Tue 22 Dec 2026, 09:00 CET". The zone stays visible because a routine can
/// be scheduled in another one.
pub(crate) fn local(seconds: i64) -> String {
    let timestamp = seconds as libc::time_t;
    let mut calendar = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: Both pointers refer to live values. localtime_r initializes calendar on success.
    if unsafe { libc::localtime_r(&timestamp, calendar.as_mut_ptr()) }.is_null() {
        return "Time unavailable".into();
    }
    // SAFETY: localtime_r returned a nonnull value and initialized the calendar.
    let calendar = unsafe { calendar.assume_init() };
    let mut zone = [0u8; 32];
    // SAFETY: The buffer and its length match, and the format is a C string.
    let length = unsafe {
        libc::strftime(
            zone.as_mut_ptr().cast(),
            zone.len(),
            c"%Z".as_ptr(),
            &calendar,
        )
    };
    describe(&calendar, &String::from_utf8_lossy(&zone[..length]))
}

fn describe(calendar: &libc::tm, zone: &str) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let name = |names: &[&'static str], index: i32| {
        usize::try_from(index)
            .ok()
            .and_then(|index| names.get(index).copied())
            .unwrap_or_default()
    };
    format!(
        "{} {} {} {}, {:02}:{:02} {zone}",
        name(&DAYS, calendar.tm_wday),
        calendar.tm_mday,
        name(&MONTHS, calendar.tm_mon),
        calendar.tm_year + 1900,
        calendar.tm_hour,
        calendar.tm_min,
    )
    .trim_end()
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_reads_as_a_weekday_a_date_and_a_named_zone() {
        // SAFETY: tm holds only integers and a pointer, for which zero is valid.
        let mut calendar: libc::tm = unsafe { std::mem::zeroed() };
        calendar.tm_year = 126;
        calendar.tm_mon = 11;
        calendar.tm_mday = 22;
        calendar.tm_wday = 2;
        calendar.tm_hour = 9;
        calendar.tm_min = 5;
        assert_eq!(describe(&calendar, "CET"), "Tue 22 Dec 2026, 09:05 CET");
        assert_eq!(describe(&calendar, ""), "Tue 22 Dec 2026, 09:05");
    }

    #[test]
    fn this_device_formats_its_own_zone() {
        let text = local(1_798_000_000);
        assert!(text.contains(" Dec 2026, "), "{text}");
    }
}
