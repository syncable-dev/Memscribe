//! The dashboard: how much was captured, what kind, and when.

use crate::catalog::{known_time, Catalog, SessionKind};
use crate::live::StoreInfo;
use crate::views::{files_of, DecisionSummary, FileSummary};
use serde::Serialize;
use std::collections::BTreeMap;
use time::{Date, Duration, Month, OffsetDateTime};

/// How many files the dashboard ranks.
const TOP_FILES: usize = 8;
/// How many decisions the dashboard lists.
const RECENT_DECISIONS: usize = 6;

/// Everything the dashboard shows.
#[derive(Debug, Serialize)]
pub struct Overview<'a> {
    pub store: &'a StoreInfo,
    pub totals: Totals,
    pub origins: Vec<Tally>,
    pub stands: Vec<Tally>,
    pub markers: Vec<Tally>,
    pub activity: Activity,
    pub top_files: Vec<FileSummary>,
    pub recent_decisions: Vec<DecisionSummary<'a>>,
}

/// Headline counts.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Totals {
    pub decisions: usize,
    pub bans: usize,
    pub conversations: usize,
    pub episodes: usize,
    pub files: usize,
    pub agent_sessions: usize,
    pub git_commits: usize,
    pub bindings: usize,
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// How many nodes carry one value of some field.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Tally {
    pub key: String,
    pub count: usize,
}

/// How wide one bar of the activity chart is.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Day,
    Week,
    Month,
}

/// Decisions over time.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Activity {
    pub bucket: Bucket,
    pub points: Vec<ActivityPoint>,
}

/// One bar of the activity chart.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ActivityPoint {
    /// The bucket's first day, `YYYY-MM-DD`.
    pub start: String,
    pub decisions: usize,
    pub bans: usize,
}

/// Build the dashboard.
#[must_use]
pub fn overview<'a>(catalog: &'a Catalog, store: &'a StoreInfo) -> Overview<'a> {
    let files = files_of(catalog);
    let decided: Vec<(OffsetDateTime, bool)> = catalog
        .decisions()
        .iter()
        .filter_map(|d| known_time(d.record.timestamp).map(|t| (t, d.record.is_ban)))
        .collect();
    Overview {
        store,
        totals: totals(catalog, files.len()),
        origins: tally(catalog.decisions().iter().map(|d| d.record.origin)),
        stands: tally(
            catalog
                .decisions()
                .iter()
                .filter_map(|d| d.record.stand.as_ref().map(|s| s.kind)),
        ),
        markers: tally(
            catalog
                .conversations()
                .iter()
                .flat_map(|c| c.span.markers.iter().map(|m| m.category)),
        ),
        activity: activity(&decided),
        top_files: files.into_iter().take(TOP_FILES).collect(),
        recent_decisions: recent_decisions(catalog),
    }
}

fn totals(catalog: &Catalog, files: usize) -> Totals {
    let diffs = catalog.episodes().iter().map(|e| &e.episode.diff);
    Totals {
        decisions: catalog.decisions().len(),
        bans: catalog
            .decisions()
            .iter()
            .filter(|d| d.record.is_ban)
            .count(),
        conversations: catalog.conversations().len(),
        episodes: catalog.episodes().len(),
        files,
        agent_sessions: session_count(catalog, SessionKind::Agent),
        git_commits: session_count(catalog, SessionKind::GitCommit),
        bindings: catalog.bindings().len(),
        lines_added: diffs.clone().map(|d| u64::from(d.added_lines)).sum(),
        lines_removed: diffs.map(|d| u64::from(d.removed_lines)).sum(),
    }
}

fn session_count(catalog: &Catalog, kind: SessionKind) -> usize {
    catalog.sessions().iter().filter(|s| s.kind == kind).count()
}

/// Count each distinct value, most common first, keyed by its serde name.
fn tally<T: Serialize>(values: impl Iterator<Item = T>) -> Vec<Tally> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for value in values {
        *counts.entry(serde_name(&value)).or_default() += 1;
    }
    let mut tallies: Vec<Tally> = counts
        .into_iter()
        .map(|(key, count)| Tally { key, count })
        .collect();
    tallies.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
    tallies
}

fn serde_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::from("other"),
    }
}

fn recent_decisions(catalog: &Catalog) -> Vec<DecisionSummary<'_>> {
    let mut decisions: Vec<_> = catalog.decisions().iter().collect();
    decisions.sort_by(|a, b| {
        known_time(b.record.timestamp)
            .cmp(&known_time(a.record.timestamp))
            .then(b.position.cmp(&a.position))
    });
    decisions
        .into_iter()
        .take(RECENT_DECISIONS)
        .map(|d| DecisionSummary::of(catalog, d))
        .collect()
}

/// The most bars the chart draws; older ones fall off the left.
const MAX_BARS: usize = 120;
/// The fewest days a day-by-day chart spans, so one busy day is not one bar.
const MIN_DAYS_SHOWN: i64 = 14;
/// Spans up to this many days are drawn by day.
const MAX_DAYS_BY_DAY: i64 = 92;
/// Spans up to this many days are drawn by week; longer ones by month.
const MAX_DAYS_BY_WEEK: i64 = 730;

/// Decisions per day, week or month — whichever keeps the chart readable.
#[must_use]
pub fn activity(decided: &[(OffsetDateTime, bool)]) -> Activity {
    let dates: Vec<(Date, bool)> = decided.iter().map(|(t, ban)| (t.date(), *ban)).collect();
    let (Some(first), Some(last)) = (
        dates.iter().map(|(d, _)| *d).min(),
        dates.iter().map(|(d, _)| *d).max(),
    ) else {
        return Activity {
            bucket: Bucket::Day,
            points: Vec::new(),
        };
    };
    let bucket = Bucket::fitting((last - first).whole_days());
    let first = match bucket {
        Bucket::Day => first.min(last - Duration::days(MIN_DAYS_SHOWN - 1)),
        _ => first,
    };

    let mut counts: BTreeMap<Date, (usize, usize)> = BTreeMap::new();
    for (date, ban) in dates {
        let bar = counts.entry(bucket.start_of(date)).or_default();
        bar.0 += 1;
        bar.1 += usize::from(ban);
    }
    let mut points = Vec::new();
    let mut start = bucket.start_of(first);
    while start <= last {
        let (decisions, bans) = counts.get(&start).copied().unwrap_or_default();
        points.push(ActivityPoint {
            start: day_string(start),
            decisions,
            bans,
        });
        start = bucket.after(start);
    }
    let overflow = points.len().saturating_sub(MAX_BARS);
    points.drain(..overflow);
    Activity { bucket, points }
}

impl Bucket {
    fn fitting(span_days: i64) -> Bucket {
        if span_days <= MAX_DAYS_BY_DAY {
            Bucket::Day
        } else if span_days <= MAX_DAYS_BY_WEEK {
            Bucket::Week
        } else {
            Bucket::Month
        }
    }

    fn start_of(self, date: Date) -> Date {
        match self {
            Bucket::Day => date,
            Bucket::Week => {
                date - Duration::days(i64::from(date.weekday().number_days_from_monday()))
            }
            Bucket::Month => date.replace_day(1).unwrap_or(date),
        }
    }

    fn after(self, start: Date) -> Date {
        match self {
            Bucket::Day => start + Duration::days(1),
            Bucket::Week => start + Duration::weeks(1),
            Bucket::Month => first_of_next_month(start),
        }
    }
}

fn first_of_next_month(date: Date) -> Date {
    let (year, month) = match date.month() {
        Month::December => (date.year() + 1, Month::January),
        month => (date.year(), month.next()),
    };
    Date::from_calendar_date(year, month, 1).unwrap_or(date + Duration::days(31))
}

fn day_string(date: Date) -> String {
    format!(
        "{}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn starts(activity: &Activity) -> Vec<&str> {
        activity.points.iter().map(|p| p.start.as_str()).collect()
    }

    #[test]
    fn no_decisions_draw_no_bars() {
        assert_eq!(activity(&[]).points, vec![]);
    }

    #[test]
    fn a_short_span_is_drawn_by_day_over_at_least_two_weeks() {
        let decided = [
            (datetime!(2026-06-20 09:00 UTC), false),
            (datetime!(2026-06-22 10:00 UTC), true),
            (datetime!(2026-06-22 11:00 UTC), false),
        ];

        let chart = activity(&decided);

        assert_eq!(chart.bucket, Bucket::Day);
        assert_eq!(chart.points.len(), 14);
        assert_eq!(chart.points.first().unwrap().start, "2026-06-09");
        let last = chart.points.last().unwrap();
        assert_eq!(
            (last.start.as_str(), last.decisions, last.bans),
            ("2026-06-22", 2, 1)
        );
        assert_eq!(chart.points.iter().map(|p| p.decisions).sum::<usize>(), 3);
    }

    #[test]
    fn a_span_of_months_is_drawn_by_week_starting_monday() {
        let decided = [
            (datetime!(2026-01-07 12:00 UTC), false),
            (datetime!(2026-06-03 12:00 UTC), false),
        ];

        let chart = activity(&decided);

        assert_eq!(chart.bucket, Bucket::Week);
        assert_eq!(starts(&chart).first(), Some(&"2026-01-05"));
        assert_eq!(starts(&chart).last(), Some(&"2026-06-01"));
    }

    #[test]
    fn a_span_of_years_is_drawn_by_month() {
        let decided = [
            (datetime!(2023-11-15 12:00 UTC), false),
            (datetime!(2026-02-02 12:00 UTC), false),
        ];

        let chart = activity(&decided);

        assert_eq!(chart.bucket, Bucket::Month);
        assert_eq!(
            starts(&chart)[..3],
            ["2023-11-01", "2023-12-01", "2024-01-01"]
        );
        assert_eq!(starts(&chart).last(), Some(&"2026-02-01"));
    }
}
