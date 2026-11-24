//! The time range read for each choice on the Email page. "Last N days" counts today as the first day and starts
//! at midnight, the way people mean it ("last 2 days" = yesterday and today).
use chrono::{DateTime, Duration, NaiveTime, TimeZone};

pub const PERIODS: &[&str] = &["24h", "yesterday", "2d", "3d", "7d", "14d", "28d"];
pub const DEFAULT: &str = "2d";

fn midnight<Tz: TimeZone>(now: &DateTime<Tz>, days_back: i64) -> DateTime<Tz> {
    let day = now.date_naive() - Duration::days(days_back);
    let naive = day.and_time(NaiveTime::MIN);
    // On a day that starts with a clock change there is no 00:00: take the earliest valid time.
    now.timezone()
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| now.timezone().from_utc_datetime(&naive))
}

/// (since, until) in Unix milliseconds, or None for an unknown period.
pub fn range<Tz: TimeZone>(period: &str, now: DateTime<Tz>) -> Option<(i64, i64)> {
    let ms = |t: &DateTime<Tz>| t.timestamp_millis();
    let until = ms(&now);
    Some(match period {
        "24h" => (ms(&(now.clone() - Duration::hours(24))), until),
        "yesterday" => (ms(&midnight(&now, 1)), ms(&midnight(&now, 0))),
        _ => {
            let days: i64 = period.strip_suffix('d')?.parse().ok().filter(|d| (1..=31).contains(d))?;
            (ms(&midnight(&now, days - 1)), until)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn periods_start_at_local_midnight() {
        let ist = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
        let now = ist.with_ymd_and_hms(2026, 11, 17, 15, 30, 0).unwrap();
        let at = |d: u32, h: u32| ist.with_ymd_and_hms(2026, 11, d, h, 0, 0).unwrap().timestamp_millis();
        let n = now.timestamp_millis();
        assert_eq!(range("24h", now), Some((n - 24 * 3600 * 1000, n)));
        assert_eq!(range("yesterday", now), Some((at(16, 0), at(17, 0))));
        assert_eq!(range("2d", now), Some((at(16, 0), n)));
        assert_eq!(range("3d", now), Some((at(15, 0), n)));
        assert_eq!(range("7d", now), Some((at(11, 0), n)));
        assert_eq!(range("28d", now).unwrap().0, ist.with_ymd_and_hms(2026, 10, 21, 0, 0, 0).unwrap().timestamp_millis());
        assert_eq!(range("forever", now), None);
        assert_eq!(range("0d", now), None);
        assert!(PERIODS.iter().all(|p| range(p, now).is_some()) && PERIODS.contains(&DEFAULT));
    }
}
