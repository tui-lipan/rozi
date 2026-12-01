//! When a usage limit an agent displays lifts.
//!
//! Agents print the reset as local wall-clock text: Codex's `1:55 PM` (today) or
//! `Nov 25th, 2026 8:11 PM`, Claude's `2pm`, `2:30pm (Europe/Warsaw)` or `Dec 3, 9am`. Antigravity
//! prints a countdown instead, `in 2h17m49s`, which never updates. The notice stays on screen after
//! that moment, so reading the time is what lets a stale one stop counting.

use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};

static RESET: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(concat!(
        r"^(?:(?<month>[a-z]{3})[a-z]*\.?\s+(?<day>\d{1,2})(?:st|nd|rd|th)?,?",
        r"(?:\s+(?<year>\d{4}),?)?\s+(?:at\s+)?)?",
        r"(?<hour>\d{1,2})(?::(?<minute>\d{2}))?\s*(?<meridiem>am|pm)?$",
    ))
    .expect("valid usage-limit reset pattern")
});

/// A countdown: `in 2h17m49s`, `in 1d 3h`, `in 45m`.
static DELAY: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(
        r"^in\s+(?:(?<d>\d+)d\s*)?(?:(?<h>\d+)h\s*)?(?:(?<m>\d+)m\s*)?(?:(?<s>\d+)s)?$",
    )
    .expect("valid usage-limit delay pattern")
});

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// When the limit displayed as `reset` lifts, or `None` when the text is not a time this reads.
///
/// `seen` is when the notice was first on screen. A time without a date is its occurrence nearest
/// that moment, which covers both Codex's same-day `1:55 PM` and a Claude reset just past midnight;
/// a date without a year is likewise its nearest occurrence. A countdown runs from that moment too.
/// A trailing `(Zone/Name)` is ignored: the agent runs on this host, so it names the local zone.
pub(crate) fn lifts_at(reset: &str, seen: SystemTime) -> Option<SystemTime> {
    let text = reset.trim().trim_end_matches('.').to_ascii_lowercase();
    let text = text
        .rsplit_once('(')
        .filter(|(_, zone)| zone.ends_with(')'))
        .map_or(text.as_str(), |(time, _)| time)
        .trim();
    if let Some(captures) = DELAY.captures(text) {
        let seconds = [("d", 86_400), ("h", 3_600), ("m", 60), ("s", 1)]
            .into_iter()
            .filter_map(|(unit, scale)| {
                let value = captures.name(unit)?.as_str().parse::<u64>().ok()?;
                Some(value.saturating_mul(scale))
            })
            .reduce(u64::saturating_add)?;
        return seen.checked_add(std::time::Duration::from_secs(seconds));
    }
    let captures = RESET.captures(text)?;
    let number = |name: &str| {
        captures
            .name(name)
            .and_then(|m| m.as_str().parse::<u32>().ok())
    };
    let mut hour = number("hour")?;
    match captures.name("meridiem").map(|m| m.as_str()) {
        Some(_) if !(1..=12).contains(&hour) => return None,
        Some("am") => hour %= 12,
        Some(_) => hour = hour % 12 + 12,
        None => {}
    }
    let time = NaiveTime::from_hms_opt(hour, number("minute").unwrap_or(0), 0)?;
    let seen = DateTime::<Local>::from(seen);
    let at = match captures.name("month") {
        None => nearest(seen, |offset| {
            Some(seen.date_naive() + Duration::days(offset)).map(|date| date.and_time(time))
        })?,
        Some(month) => {
            let month = MONTHS.iter().position(|name| *name == month.as_str())? as u32 + 1;
            let day = number("day")?;
            match number("year") {
                Some(year) => {
                    local(NaiveDate::from_ymd_opt(year as i32, month, day)?.and_time(time))?
                }
                None => nearest(seen, |offset| {
                    NaiveDate::from_ymd_opt(seen.year() + offset as i32, month, day)
                        .map(|date| date.and_time(time))
                })?,
            }
        }
    };
    Some(at.into())
}

/// Of the candidates `step(-1)`, `step(0)` and `step(1)`, the one nearest `seen`.
fn nearest(
    seen: DateTime<Local>,
    step: impl Fn(i64) -> Option<NaiveDateTime>,
) -> Option<DateTime<Local>> {
    (-1..=1)
        .filter_map(|offset| local(step(offset)?))
        .min_by_key(|candidate| (*candidate - seen).abs())
}

/// A local wall-clock time as an instant; the earlier one when a clock change repeats it.
fn local(at: NaiveDateTime) -> Option<DateTime<Local>> {
    Local.from_local_datetime(&at).earliest()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_detection::test_local_time as at;

    #[test]
    fn reads_the_reset_times_agents_print() {
        let seen = at("2026-11-24 09:30");
        for (reset, expected) in [
            // Codex: today, or a full date.
            ("1:55 PM", "2026-11-24 13:55"),
            ("Nov 25th, 2026 8:11 PM", "2026-11-25 20:11"),
            // Claude: a bare hour, with its zone, and a weekly reset with no year.
            ("2pm", "2026-11-24 14:00"),
            ("12:30am (Europe/Warsaw)", "2026-11-24 00:30"),
            ("Dec 3, 9am", "2026-12-03 09:00"),
            ("Jan 2 at 9am", "2027-01-02 09:00"),
            // Antigravity: a countdown from the sighting.
            ("in 2h30m", "2026-11-24 12:00"),
        ] {
            assert_eq!(lifts_at(reset, seen), Some(at(expected)), "{reset}");
        }
        assert_eq!(
            lifts_at("in 2h17m49s", seen),
            Some(seen + std::time::Duration::from_secs(8_269))
        );
        for unreadable in ["soon", "13pm", "Smarch 3, 2pm", ""] {
            assert_eq!(lifts_at(unreadable, seen), None, "{unreadable}");
        }
    }

    /// A time without a date is the occurrence nearest the sighting, on either side of midnight.
    #[test]
    fn a_time_without_a_date_is_its_occurrence_nearest_the_sighting() {
        assert_eq!(
            lifts_at("2am", at("2026-11-24 23:00")),
            Some(at("2026-11-25 02:00"))
        );
        // Seen after the reset already passed: it is behind, not a day ahead.
        assert_eq!(
            lifts_at("1:55 PM", at("2026-11-24 14:10")),
            Some(at("2026-11-24 13:55"))
        );
    }
}
