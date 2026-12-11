use std::str::FromStr;

use chrono::{DateTime, Duration, Local, Utc};
use croner::Cron;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Schedule {
    #[default]
    Manual,
    Interval {
        minutes: u32,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
    Cron {
        expression: String,
    },
}

impl Schedule {
    pub(super) fn from_hours(hours: u32) -> Self {
        if hours == 0 {
            Self::Manual
        } else {
            Self::Interval {
                minutes: hours.saturating_mul(60),
            }
        }
    }

    /// Keep the old interval field usable for exact-hour schedules in older exports.
    pub(super) fn legacy_hours(&self) -> u32 {
        match *self {
            Self::Interval { minutes } if minutes % 60 == 0 => minutes / 60,
            _ => 0,
        }
    }

    pub(super) fn valid(&self, now: DateTime<Utc>) -> bool {
        match self {
            Self::Manual => true,
            Self::Interval { minutes } => (1..=7 * 24 * 60).contains(minutes),
            Self::Daily { hour, minute } => *hour < 24 && *minute < 60,
            Self::Cron { expression } => {
                expression.len() <= 128
                    && self
                        .calendar()
                        .and_then(|cron| {
                            cron.find_next_occurrence(&now.with_timezone(&Local), false)
                                .ok()
                        })
                        .is_some()
            }
        }
    }

    /// Calculate in the local time zone for calendar schedules. One past occurrence can run
    /// after sleep, then the attempt time advances directly to the next future occurrence.
    pub(super) fn next_after(&self, since: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            Self::Manual => None,
            Self::Interval { minutes } => {
                since.checked_add_signed(Duration::minutes(i64::from(*minutes)))
            }
            Self::Daily { .. } | Self::Cron { .. } => self
                .calendar()?
                .find_next_occurrence(&since.with_timezone(&Local), false)
                .ok()
                .map(|at| at.with_timezone(&Utc)),
        }
    }

    /// The scheduler runs at minute resolution, including six-field expressions with second zero.
    fn calendar(&self) -> Option<Cron> {
        match self {
            Self::Daily { hour, minute } => Cron::from_str(&format!("{minute} {hour} * * *")).ok(),
            Self::Cron { expression } => {
                let count = expression.split_whitespace().count();
                if count != 5 && !(count == 6 && expression.split_whitespace().next() == Some("0"))
                {
                    return None;
                }
                Cron::from_str(expression).ok()
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SavedSchedule {
    pub(super) schedule: Schedule,
    pub(super) enabled_at: DateTime<Utc>,
}

impl SavedSchedule {
    pub(super) fn next(&self, attempt: Option<&str>) -> Option<DateTime<Utc>> {
        let since = timestamp(attempt).map_or(self.enabled_at, |at| at.max(self.enabled_at));
        self.schedule.next_after(since)
    }
}

pub(super) fn timestamp(at: Option<&str>) -> Option<DateTime<Utc>> {
    Some(DateTime::parse_from_rfc3339(at?).ok()?.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    #[test]
    fn recurring_and_calendar_plans_move_past_the_last_attempt() {
        let start = Local
            .with_ymd_and_hms(2026, 12, 3, 9, 16, 30)
            .single()
            .unwrap()
            .to_utc();
        let interval = SavedSchedule {
            schedule: Schedule::Interval { minutes: 2 },
            enabled_at: start,
        };
        assert_eq!(interval.next(None).unwrap(), start + Duration::minutes(2));
        let attempt = (start + Duration::hours(5)).to_rfc3339();
        assert_eq!(
            interval.next(Some(&attempt)).unwrap(),
            start + Duration::hours(5) + Duration::minutes(2)
        );
        let daily = Schedule::Daily {
            hour: 9,
            minute: 30,
        };
        let next = daily.next_after(start).unwrap().with_timezone(&Local);
        assert_eq!((next.hour(), next.minute()), (9, 30));
        let cron = Schedule::Cron {
            expression: "0 */15 * * * ?".into(),
        };
        assert!(cron.valid(start));
        assert_eq!(
            cron.next_after(start)
                .unwrap()
                .with_timezone(&Local)
                .minute(),
            30
        );
        assert!(!Schedule::Cron {
            expression: "*/5 * * * * *".into()
        }
        .valid(start));
        assert!(!Schedule::Cron {
            expression: "0 25 * * *".into()
        }
        .valid(start));
    }
}
