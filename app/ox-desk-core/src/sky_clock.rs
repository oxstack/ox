//! Pure clock-derived sky state (phase, sun/moon arc, moon phase) shared with
//! mobile without requiring network access or `chrono`.

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkyPhase {
    Night,
    Dawn,
    Day,
    Dusk,
}

/// Everything a clock-only pixel horizon needs to draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockSky {
    pub phase: SkyPhase,
    pub moon: bool,
    /// Horizontal position `0.0..=1.0` across the header arc.
    pub x: f32,
    /// Elevation `(-0.3)..=1.0` above the stepped hills.
    pub height: f32,
    /// Lunar cycle `0.0` (new) .. `0.5` (full) .. `1.0`.
    pub moon_phase: f32,
}

impl ClockSky {
    /// Compute the sky for a given Unix timestamp and local minutes after midnight (`0..1440`).
    pub fn at(unix_secs: i64, local_minutes: f64) -> Self {
        let minutes = local_minutes.rem_euclid(1440.0);
        // Equinox solar arc: sunrise 06:00, solar noon 12:00, sunset 18:00 local time.
        let hour_angle = minutes / 4.0 - 180.0;
        let elevation = hour_angle.to_radians().cos().asin().to_degrees();
        let phase = if elevation < -6.0 {
            SkyPhase::Night
        } else if elevation < 3.0 {
            if hour_angle < 0.0 {
                SkyPhase::Dawn
            } else {
                SkyPhase::Dusk
            }
        } else {
            SkyPhase::Day
        };
        let (moon, x, height) = if phase == SkyPhase::Night {
            let since_noon = hour_angle.rem_euclid(360.0);
            let night = ((since_noon - 90.0) / 180.0).clamp(0.04, 0.96);
            (
                true,
                night as f32,
                0.25 + 0.6 * (std::f64::consts::PI * night).sin() as f32,
            )
        } else {
            (
                false,
                (0.5 + hour_angle / 180.0).clamp(0.03, 0.97) as f32,
                (elevation / 90.0).clamp(-0.3, 1.0) as f32,
            )
        };
        Self {
            phase,
            moon,
            x,
            height,
            moon_phase: moon_phase(unix_secs as f64),
        }
    }

    /// Compute the current local sky without network calls.
    pub fn now() -> Self {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Self::at(unix, local_minutes_now(unix))
    }
}

/// Moon phase as a fraction of the synodic month (`0` new, `0.5` full).
pub fn moon_phase(unix_secs: f64) -> f32 {
    const SYNODIC: f64 = 29.530_588_853;
    let jd = unix_secs / 86_400.0 + 2_440_587.5;
    let age = (jd - 2_451_550.26).rem_euclid(SYNODIC);
    (age / SYNODIC) as f32
}

/// Today where the user is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDay {
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31.
    pub day: u8,
    /// 1 to 366.
    pub of_year: u16,
}

impl LocalDay {
    pub fn now() -> Self {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        #[cfg(unix)]
        if let Some(tm) = local_time(unix) {
            return Self {
                month: (tm.tm_mon + 1) as u8,
                day: tm.tm_mday as u8,
                of_year: (tm.tm_yday + 1) as u16,
            };
        }
        Self::from_unix_days(unix.div_euclid(86_400))
    }

    /// The Gregorian date of a day counted from 1970-01-01.
    pub fn from_unix_days(days: i64) -> Self {
        // Count years from March, so a leap day is the last day of its year.
        let era_day = (days + 719_468).rem_euclid(146_097);
        let year = (era_day - era_day / 1_460 + era_day / 36_524 - era_day / 146_096) / 365;
        let from_march = era_day - (365 * year + year / 4 - year / 100);
        let index = (5 * from_march + 2) / 153;
        let month = if index < 10 { index + 3 } else { index - 9 };
        // A year from March holds the leap day of the calendar year it ends in.
        let leap = year % 4 == 0 && (year % 100 != 0 || year == 0);
        let of_year = if from_march >= 306 {
            from_march - 305
        } else {
            from_march + 60 + i64::from(leap)
        };
        Self {
            month: month as u8,
            day: (from_march - (153 * index + 2) / 5 + 1) as u8,
            of_year: of_year as u16,
        }
    }
}

#[cfg(unix)]
fn local_time(unix_secs: i64) -> Option<libc::tm> {
    let time = unix_secs as libc::time_t;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: both pointers are valid for the call, and `localtime_r` initializes `tm` when it
    // returns a non-null pointer.
    let ptr = unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) };
    (!ptr.is_null()).then(|| unsafe { tm.assume_init() })
}

#[cfg(unix)]
fn local_minutes_now(unix_secs: i64) -> f64 {
    local_time(unix_secs).map_or_else(
        || ((unix_secs.rem_euclid(86_400)) / 60) as f64,
        |tm| f64::from(tm.tm_hour * 60 + tm.tm_min),
    )
}

#[cfg(not(unix))]
fn local_minutes_now(unix_secs: i64) -> f64 {
    ((unix_secs.rem_euclid(86_400)) / 60) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_sky_follows_day_dawn_dusk_and_night() {
        assert_eq!(ClockSky::at(0, 0.0).phase, SkyPhase::Night);
        assert!(ClockSky::at(0, 0.0).moon);
        assert_eq!(ClockSky::at(0, 5.0 * 60.0 + 50.0).phase, SkyPhase::Dawn);
        let noon = ClockSky::at(0, 12.0 * 60.0);
        assert_eq!(noon.phase, SkyPhase::Day);
        assert!(!noon.moon);
        assert!((noon.x - 0.5).abs() < 0.01);
        assert_eq!(ClockSky::at(0, 18.0 * 60.0 + 10.0).phase, SkyPhase::Dusk);
        assert_eq!(ClockSky::at(0, 23.0 * 60.0).phase, SkyPhase::Night);
    }

    #[test]
    fn moon_phase_matches_known_full_moon() {
        // 2000-01-21 04:40 UTC was a full moon.
        let unix = 948_429_600.0;
        assert!((moon_phase(unix) - 0.5).abs() < 0.03);
    }

    #[test]
    fn a_day_count_gives_the_calendar_date_and_the_day_of_the_year() {
        let day = |month, day, of_year| LocalDay {
            month,
            day,
            of_year,
        };
        for (days, expected) in [
            (0, day(1, 1, 1)),
            (-1, day(12, 31, 365)),
            // 2000 is a leap year and 2100 is not.
            (11_016, day(2, 29, 60)),
            (11_017, day(3, 1, 61)),
            (47_540, day(2, 28, 59)),
            (47_541, day(3, 1, 60)),
            // Day 256 falls on 13 September, or on the 12th in a leap year.
            (20_709, day(9, 13, 256)),
            (21_439, day(9, 12, 256)),
            (20_818, day(12, 31, 365)),
        ] {
            assert_eq!(LocalDay::from_unix_days(days), expected, "{days}");
        }
    }
}
