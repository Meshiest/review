//! Times in rows and bylines: how long ago something happened, with the full
//! date and time in the local time zone in a tooltip.

use std::fmt::Display;

use chrono::{DateTime, Local, TimeZone, Utc};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Stateful, StatefulInteractiveElement as _, div,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::v_flex;

use crate::model::{Timestamp, relative_time};

/// `when` in full in the local time zone:
/// "Saturday, November 21, 2026 at 3:04 PM (UTC−08:00)".
#[must_use]
pub fn full_date(when: Timestamp) -> String {
    full_date_in(&when.with_timezone(&Local))
}

/// [`full_date`] in the zone `when` is already in.
fn full_date_in<Tz: TimeZone>(when: &DateTime<Tz>) -> String
where
    Tz::Offset: Display,
{
    // A minus sign, not a hyphen, before a zone west of UTC.
    let offset = when.format("%:z").to_string().replacen('-', "\u{2212}", 1);
    format!(
        "{} (UTC{offset})",
        when.format("%A, %B %-d, %Y at %-I:%M %p")
    )
}

/// How long ago `when` was: "now", "45m", "4d".
#[must_use]
pub fn ago(when: Timestamp) -> String {
    let minutes = (Utc::now() - when).num_minutes().max(0);
    relative_time(u32::try_from(minutes).unwrap_or(u32::MAX))
}

/// `label` with `lines` in a tooltip, one per line: the full dates behind a
/// relative time or a duration. No lines, no tooltip.
pub fn dated(
    id: impl Into<ElementId>,
    label: impl IntoElement,
    lines: impl IntoIterator<Item = String>,
) -> Stateful<Div> {
    let lines: Vec<SharedString> = lines.into_iter().map(SharedString::from).collect();
    div()
        .id(id)
        .when(!lines.is_empty(), |el| {
            el.tooltip(move |window, cx| {
                let lines = lines.clone();
                Tooltip::element(move |_, _| {
                    v_flex().children(lines.iter().map(|line| {
                        let selector = format!("date-tooltip:{line}");
                        div().debug_selector(move || selector).child(line.clone())
                    }))
                })
                .build(window, cx)
            })
        })
        .child(label)
}

/// How long ago `when` was, with its full date on hover.
pub fn time(id: impl Into<ElementId>, when: Timestamp) -> Stateful<Div> {
    dated(id, ago(when), [full_date(when)])
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn at(offset_hours: i32, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<FixedOffset> {
        FixedOffset::east_opt(offset_hours * 3600)
            .unwrap()
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .unwrap()
    }

    #[test]
    fn full_dates_name_the_day_the_time_and_the_offset() {
        assert_eq!(
            full_date_in(&at(-8, 2026, 11, 21, 15, 4)),
            "Saturday, November 21, 2026 at 3:04 PM (UTC\u{2212}08:00)"
        );
        assert_eq!(
            full_date_in(&at(0, 2026, 1, 5, 0, 30)),
            "Monday, January 5, 2026 at 12:30 AM (UTC+00:00)"
        );
        assert_eq!(
            full_date_in(&at(5, 2026, 7, 4, 12, 0)),
            "Saturday, July 4, 2026 at 12:00 PM (UTC+05:00)"
        );
    }

    #[test]
    fn half_hour_zones_keep_their_minutes() {
        let india = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
        let when = Utc.with_ymd_and_hms(2026, 3, 1, 9, 0, 0).unwrap();
        assert_eq!(
            full_date_in(&when.with_timezone(&india)),
            "Sunday, March 1, 2026 at 2:30 PM (UTC+05:30)"
        );
    }

    #[test]
    fn ago_counts_from_now() {
        assert_eq!(ago(Utc::now()), "now");
        assert_eq!(ago(Utc::now() - chrono::Duration::minutes(45)), "45m");
        assert_eq!(ago(Utc::now() + chrono::Duration::minutes(5)), "now");
    }
}
