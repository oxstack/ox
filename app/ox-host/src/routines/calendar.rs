use chrono::{Datelike, Days, LocalResult, NaiveDate, TimeZone, Utc};
use chrono_tz::{GapInfo, Tz};
use ox_desk_core::routines::{RoutineSchedule, RoutineTime};

pub(crate) struct Calendar {
    zone: Tz,
    time: RoutineTime,
}

impl Calendar {
    pub(crate) fn new(schedule: &RoutineSchedule) -> Result<Self, String> {
        let zone = schedule
            .timezone
            .parse()
            .map_err(|_| "Enter an IANA timezone, such as Europe/Oslo.")?;
        let (hour, minute) = match &schedule.time {
            RoutineTime::Interval { hours: 0 } => {
                return Err("Enter a positive number of hours.".into());
            }
            RoutineTime::Interval { .. } => (0, 0),
            RoutineTime::Once { date, hour, minute } => {
                parse_date(date)?;
                (*hour, *minute)
            }
            RoutineTime::Daily { hour, minute } => (*hour, *minute),
            RoutineTime::Weekly {
                weekdays,
                hour,
                minute,
            } => {
                if weekdays.is_empty() || weekdays.iter().any(|day| !(1..=7).contains(day)) {
                    return Err("Choose weekdays from 1 (Monday) through 7 (Sunday).".into());
                }
                (*hour, *minute)
            }
        };
        if hour >= 24 || minute >= 60 {
            return Err("Choose a valid local time.".into());
        }
        Ok(Self {
            zone,
            time: schedule.time.clone(),
        })
    }

    pub(crate) fn next(&self, after: i64) -> Option<i64> {
        self.nearest(after, true)
    }

    pub(crate) fn latest(&self, at: i64) -> Option<i64> {
        self.nearest(at, false)
    }

    fn nearest(&self, reference: i64, future: bool) -> Option<i64> {
        if let RoutineTime::Interval { hours } = self.time {
            let period = i64::from(hours) * 3600;
            let slot = reference.div_euclid(period);
            return (slot + i64::from(future)).checked_mul(period);
        }
        let eligible = |time: &i64| (*time > reference) == future;
        if let RoutineTime::Once { date, .. } = &self.time {
            return self.on(parse_date(date).ok()?).filter(eligible);
        }
        let local = Utc
            .timestamp_opt(reference, 0)
            .single()?
            .with_timezone(&self.zone)
            .date_naive();
        // Adjacent local dates can map to the same instant after a dateline change.
        let candidates = (0..=8).filter_map(|distance| {
            let day = if future {
                local.checked_add_days(Days::new(distance))
            } else {
                local.checked_sub_days(Days::new(distance))
            }?;
            self.on(day).filter(eligible)
        });
        if future {
            candidates.min()
        } else {
            candidates.max()
        }
    }

    fn on(&self, date: NaiveDate) -> Option<i64> {
        let (hour, minute) = match &self.time {
            RoutineTime::Interval { .. } => return None,
            RoutineTime::Once { hour, minute, .. } | RoutineTime::Daily { hour, minute } => {
                (*hour, *minute)
            }
            RoutineTime::Weekly {
                weekdays,
                hour,
                minute,
            } => weekdays
                .contains(&(date.weekday().number_from_monday() as u8))
                .then_some((*hour, *minute))?,
        };
        let local = date.and_hms_opt(hour.into(), minute.into(), 0)?;
        match self.zone.from_local_datetime(&local) {
            LocalResult::Single(time) => Some(time.timestamp()),
            LocalResult::Ambiguous(a, b) => Some(a.min(b).timestamp()),
            LocalResult::None => GapInfo::new(&local, &self.zone)?
                .end
                .map(|time| time.timestamp()),
        }
    }
}

fn parse_date(input: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(input, "%Y-%m-%d").map_err(|_| "Enter a date as YYYY-MM-DD.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(value: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .timestamp()
    }

    #[test]
    fn intervals_repeat_in_elapsed_hours_across_clock_changes() {
        let mut schedule = RoutineSchedule {
            timezone: "Europe/Oslo".into(),
            skip_missed: false,
            time: RoutineTime::Interval { hours: 2 },
        };
        let calendar = Calendar::new(&schedule).unwrap();
        let slot = unix("2026-03-29T00:00:00Z");
        assert_eq!(calendar.next(slot - 1), Some(slot));
        assert_eq!(calendar.next(slot), Some(slot + 7200));
        assert_eq!(calendar.latest(slot + 7199), Some(slot));
        assert_eq!(calendar.latest(slot + 7200), Some(slot + 7200));
        schedule.time = RoutineTime::Interval { hours: 0 };
        assert!(Calendar::new(&schedule).is_err());
    }

    #[test]
    fn shifts_missing_time_and_runs_repeated_time_once() {
        let calendar = Calendar::new(&RoutineSchedule {
            timezone: "Europe/Oslo".into(),
            skip_missed: false,
            time: RoutineTime::Daily {
                hour: 2,
                minute: 30,
            },
        })
        .unwrap();
        assert_eq!(
            calendar.next(unix("2026-03-29T00:00:00Z")),
            Some(unix("2026-03-29T01:00:00Z"))
        );
        let repeated = unix("2026-10-25T00:30:00Z");
        assert_eq!(calendar.next(repeated - 1), Some(repeated));
        assert_eq!(
            calendar.latest(unix("2026-10-25T01:30:00Z")),
            Some(repeated)
        );
        assert_eq!(calendar.next(repeated), Some(unix("2026-10-26T01:30:00Z")));
    }
}
