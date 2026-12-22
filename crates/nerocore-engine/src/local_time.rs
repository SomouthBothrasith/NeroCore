//! Dates and times for people. The time zone comes from the caller.

/// Seconds east of UTC at a Unix time, with summer time.
pub type Zone<'a> = &'a dyn Fn(u64) -> i32;

/// The end of the year 9999. Damaged files can have any number.
const LAST: u64 = 253_402_300_799;

struct Civil {
    year: i64,
    month: i64,
    day: i64,
    second_of_day: i64,
}

fn civil(unix_seconds: u64, zone: Zone) -> Civil {
    let t = unix_seconds.min(LAST);
    let local = t as i64 + i64::from(zone(t));
    let second_of_day = local.rem_euclid(86400);
    // Days since 1 March of the year 0, so that a leap day ends its year.
    let days = local.div_euclid(86400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let month = if from_march < 10 {
        from_march + 3
    } else {
        from_march - 9
    };
    Civil {
        year: year_of_era + era * 400 + i64::from(month <= 2),
        month,
        day: day_of_year - (153 * from_march + 2) / 5 + 1,
        second_of_day,
    }
}

/// `14:32`
pub fn clock(unix_seconds: u64, zone: Zone) -> String {
    let s = civil(unix_seconds, zone).second_of_day;
    format!("{:02}:{:02}", s / 3600, s / 60 % 60)
}

/// `14:32:05`
pub fn clock_seconds(unix_seconds: u64, zone: Zone) -> String {
    let s = civil(unix_seconds, zone).second_of_day;
    format!("{}:{:02}", clock(unix_seconds, zone), s % 60)
}

/// `2026-12-22`
pub fn date(unix_seconds: u64, zone: Zone) -> String {
    let c = civil(unix_seconds, zone);
    format!("{:04}-{:02}-{:02}", c.year, c.month, c.day)
}

/// `2026-12-22 14:32`
pub fn date_time(unix_seconds: u64, zone: Zone) -> String {
    format!("{} {}", date(unix_seconds, zone), clock(unix_seconds, zone))
}

/// `UTC+07:00`
pub fn offset(unix_seconds: u64, zone: Zone) -> String {
    let s = zone(unix_seconds.min(LAST));
    let sign = if s < 0 { '-' } else { '+' };
    let minutes = s.unsigned_abs() / 60;
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

pub fn utc(_: u64) -> i32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_right_across_years_leap_days_and_zones() {
        for (t, want) in [
            (0, "1970-01-01 00:00"),
            (951_782_399, "2000-02-28 23:59"),
            (951_782_400, "2000-02-29 00:00"),
            (951_868_800, "2000-03-01 00:00"),
            (1_798_761_599, "2026-12-31 23:59"),
            (1_798_761_600, "2027-01-01 00:00"),
            (4_107_542_400, "2100-03-01 00:00"),
            (u64::MAX, "9999-12-31 23:59"),
        ] {
            assert_eq!(date_time(t, &utc), want, "{t}");
        }
        assert_eq!(date_time(0, &|_| -3600 * 5), "1969-12-31 19:00");
        assert_eq!(date_time(951_782_399, &|_| 60), "2000-02-29 00:00");
        assert_eq!(clock_seconds(3661, &utc), "01:01:01");
        // Nepal, and Newfoundland in summer.
        assert_eq!(offset(0, &|_| 20_700), "UTC+05:45");
        assert_eq!(offset(0, &|_| -9000), "UTC-02:30");
        assert_eq!(offset(0, &utc), "UTC+00:00");
    }

    #[test]
    fn the_zone_is_asked_for_each_time() {
        // Summer time ends in Berlin.
        let zone = |t| if t < 1_792_890_000 { 7200 } else { 3600 };
        assert_eq!(date_time(1_792_889_999, &zone), "2026-10-25 02:59");
        assert_eq!(date_time(1_792_890_000, &zone), "2026-10-25 02:00");
    }
}
