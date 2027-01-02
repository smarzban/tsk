//! A task's optional due date: a calendar day with no time and no time zone.
//!
//! Typed as `YYYY-MM-DD` or with a one-digit month or day (`2026-8-8`), and stored padded
//! (`2026-08-08`). Only a date that exists is stored, so the text orders the same way the
//! days do.

use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use super::{record_event, DomainError, DomainState, EditedField, EventDetail, TaskEventKind};

/// Why a due date was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DueError {
    /// Not `YYYY-M-D`: a year other than four digits, a month or day other than one or two
    /// digits, a non-digit, or a missing dash.
    Malformed,
    /// Shaped like a date, but no such day exists (`2026-02-30`, `2026-13-01`, year `0000`).
    NoSuchDay,
}

impl std::fmt::Display for DueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DueError::Malformed => write!(f, "a due date is a day written YYYY-MM-DD"),
            DueError::NoSuchDay => write!(f, "that day does not exist in the calendar"),
        }
    }
}

impl std::error::Error for DueError {}

/// Check that `text` is `YYYY-MM-DD`, or the same with a one-digit month or day, and names a
/// real day (Gregorian, year 0001 to 9999). Returns the day padded to `YYYY-MM-DD`.
pub fn parse_due(text: &str) -> Result<String, DueError> {
    let mut parts = text.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(DueError::Malformed);
    };
    let digits = |part: &str, widths: std::ops::RangeInclusive<usize>| -> Option<u32> {
        (widths.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().expect("these bytes are ASCII digits"))
    };
    let (Some(year), Some(month), Some(day)) = (
        digits(year, 4..=4),
        digits(month, 1..=2),
        digits(day, 1..=2),
    ) else {
        return Err(DueError::Malformed);
    };
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Err(DueError::NoSuchDay);
    }
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

/// A Gregorian calendar day `(year, month, day)` with `year` in `1..=9999`, `month` in
/// `1..=12`, and `day` in `1..=31`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CalendarDay {
    pub year: u32,
    pub month: u32,
    pub day: u32,
}

const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

impl CalendarDay {
    /// Parse a validated `YYYY-MM-DD` (or `YYYY-M-D`) due date into a calendar day.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let (Some(year), Some(month), Some(day), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let digits = |part: &str, widths: std::ops::RangeInclusive<usize>| -> Option<u32> {
            (widths.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse().expect("these bytes are ASCII digits"))
        };
        let (year, month, day) = (
            digits(year, 4..=4)?,
            digits(month, 1..=2)?,
            digits(day, 1..=2)?,
        );
        if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// Local calendar day at `now`, using the system's local timezone rules (UTC fallback if
    /// the OS cannot represent `now`).
    pub fn local_from_system_time(now: SystemTime) -> Self {
        local_day_and_secs_to_midnight(now).0
    }

    /// UTC calendar day for signed seconds since `UNIX_EPOCH`.
    #[cfg(test)]
    pub(crate) fn utc_from_unix_secs(secs: i64) -> Self {
        utc_parts_from_unix_secs(secs).0
    }
}

/// Convert `now` into `(local_calendar_day, seconds_until_next_local_midnight)`.
///
/// The second value is bounded to `1..=86_400` and lets an idle board wake up when the day
/// turns over so `due` flips to `overdue` without user input.
pub fn local_day_and_secs_to_midnight(now: SystemTime) -> (CalendarDay, u64) {
    let secs = match now.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(err) => {
            let d = err.duration();
            let whole = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            if d.subsec_nanos() > 0 {
                -whole.saturating_add(1)
            } else {
                -whole
            }
        }
    };
    local_day_from_unix_secs(secs)
}

fn secs_to_midnight(hour: u32, minute: u32, second: u32) -> u64 {
    let elapsed = u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second);
    86_400u64.saturating_sub(elapsed).clamp(1, 86_400)
}

/// Howard Hinnant's proleptic Gregorian civil-from-days conversion plus time-of-day in UTC.
fn utc_parts_from_unix_secs(secs: i64) -> (CalendarDay, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400) as u32;
    let hour = tod / 3600;
    let minute = (tod % 3600) / 60;
    let second = tod % 60;

    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (y + i64::from(month <= 2)).clamp(1, 9999) as u32;
    (CalendarDay { year, month, day }, hour, minute, second)
}

#[cfg(unix)]
fn local_day_from_unix_secs(secs: i64) -> (CalendarDay, u64) {
    use std::os::unix::fs::MetadataExt;
    use std::sync::{LazyLock, Mutex};

    extern "C" {
        fn tzset();
    }

    type LocaltimeStamp = Option<(u64, u64, Option<SystemTime>)>;

    // Serialize `tzset` and `localtime_r` so glibc picks up `/etc/localtime` changes (for
    // example after travel) without unsynchronized writes to C timezone globals.
    static TZ_STATE: LazyLock<Mutex<(bool, LocaltimeStamp)>> =
        LazyLock::new(|| Mutex::new((false, None)));

    let raw = secs as libc::time_t;
    if i128::from(raw) == i128::from(secs) {
        let mut guard = TZ_STATE.lock().unwrap_or_else(|poison| poison.into_inner());
        let (initialized, last_stamp) = &mut *guard;
        let current_stamp = if std::env::var_os("TZ").is_none() {
            std::fs::metadata("/etc/localtime")
                .ok()
                .map(|meta| (meta.dev(), meta.ino(), meta.modified().ok()))
        } else {
            None
        };
        if !*initialized || current_stamp != *last_stamp {
            // SAFETY: serialized under `TZ_STATE` with `localtime_r`; POSIX `tzset` refreshes
            // timezone rules from `TZ` or `/etc/localtime` so glibc reflects runtime zone changes.
            unsafe { tzset() };
            *initialized = true;
            *last_stamp = current_stamp;
        }
        // SAFETY: `libc::tm` is a C struct that accepts zero-initialization before `localtime_r`.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: `raw` and `tm` are valid stack allocations for `localtime_r`.
        let ptr = unsafe { libc::localtime_r(&raw, &mut tm) };
        drop(guard);
        if !ptr.is_null() {
            if let (Ok(year), Ok(month), Ok(day), Ok(hour), Ok(minute), Ok(second)) = (
                u32::try_from(i64::from(tm.tm_year) + 1900),
                u32::try_from(tm.tm_mon + 1),
                u32::try_from(tm.tm_mday),
                u32::try_from(tm.tm_hour),
                u32::try_from(tm.tm_min),
                u32::try_from(tm.tm_sec.min(59)),
            ) {
                if (1..=9999).contains(&year)
                    && (1..=12).contains(&month)
                    && (1..=31).contains(&day)
                {
                    return (
                        CalendarDay { year, month, day },
                        secs_to_midnight(hour, minute, second),
                    );
                }
            }
        }
    }
    let (day, hour, minute, second) = utc_parts_from_unix_secs(secs);
    (day, secs_to_midnight(hour, minute, second))
}

#[cfg(windows)]
fn local_day_from_unix_secs(secs: i64) -> (CalendarDay, u64) {
    let (utc_day, hour, minute, second) = utc_parts_from_unix_secs(secs);
    if let (Ok(year), Ok(month), Ok(day)) = (
        u16::try_from(utc_day.year),
        u16::try_from(utc_day.month),
        u16::try_from(utc_day.day),
    ) {
        let utc = windows_sys::Win32::Foundation::SYSTEMTIME {
            wYear: year,
            wMonth: month,
            wDayOfWeek: 0,
            wDay: day,
            wHour: hour as u16,
            wMinute: minute as u16,
            wSecond: second as u16,
            wMilliseconds: 0,
        };
        // SAFETY: `SYSTEMTIME` is a plain C value struct.
        let mut local: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: null timezone info asks Windows for the current local timezone rules.
        let ok = unsafe {
            windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime(
                std::ptr::null(),
                &utc,
                &mut local,
            )
        };
        if ok != 0 {
            let (year, month, day) = (
                u32::from(local.wYear),
                u32::from(local.wMonth),
                u32::from(local.wDay),
            );
            if (1..=9999).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day) {
                return (
                    CalendarDay { year, month, day },
                    secs_to_midnight(
                        u32::from(local.wHour),
                        u32::from(local.wMinute),
                        u32::from(local.wSecond).min(59),
                    ),
                );
            }
        }
    }
    (utc_day, secs_to_midnight(hour, minute, second))
}

#[cfg(not(any(unix, windows)))]
fn local_day_from_unix_secs(secs: i64) -> (CalendarDay, u64) {
    let (day, hour, minute, second) = utc_parts_from_unix_secs(secs);
    (day, secs_to_midnight(hour, minute, second))
}

/// Format a stored due date (`YYYY-MM-DD`) for a live board row against `today`.
///
/// Same year: `due Mar 15` (today or future) or `overdue Mar 15` (strictly before `today`).
/// Different year: appends the 4-digit year (`due Jun 15 2027`, `overdue Dec 20 2025`).
pub fn format_board_due(due: &str, today: CalendarDay) -> Option<String> {
    let day = CalendarDay::parse(due)?;
    let month = MONTH_NAMES[(day.month - 1) as usize];
    let prefix = if day < today { "overdue" } else { "due" };
    if day.year == today.year {
        Some(format!("{prefix} {month} {}", day.day))
    } else {
        Some(format!("{prefix} {month} {} {:04}", day.day, day.year))
    }
}

/// A due day as stored: `None` stays `None`, and a day is checked and padded.
pub(super) fn stored_due(due: Option<String>) -> Result<Option<String>, DomainError> {
    due.as_deref()
        .map(parse_due)
        .transpose()
        .map_err(DomainError::InvalidDue)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn due_detail() -> Option<EventDetail> {
    Some(EventDetail {
        fields: vec![EditedField::Due],
        ..EventDetail::default()
    })
}

impl DomainState {
    /// Give a task created in this same mutation its due date. Part of the creation, so no
    /// event of its own. A malformed date is refused.
    pub fn set_due_on_create(&mut self, id: Uuid, due: Option<String>) -> Result<(), DomainError> {
        let due = stored_due(due)?;
        self.task_mut(id)?.due = due;
        Ok(())
    }

    /// Set or clear one task's due date as an edit, with no undo entry (the CLI's
    /// `edit --due` and `--clear-due`). Returns whether the task changed.
    pub fn edit_due(&mut self, id: Uuid, due: Option<String>) -> Result<bool, DomainError> {
        let due = stored_due(due)?;
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if task.soft_deleted {
            return Err(DomainError::SoftDeleted(id));
        }
        if task.due == due {
            return Ok(false);
        }
        let task = self.task_mut(id)?;
        task.due = due;
        record_event(
            task,
            TaskEventKind::Edited,
            SystemTime::now(),
            None,
            due_detail(),
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ProvenanceOrigin, TaskEdit, TaskScope};

    /// A page save's day joins its `edited` event and pushes no undo entry; a day that does not
    /// exist is refused before anything changes.
    #[test]
    fn a_page_saves_due_day_joins_the_edited_event_and_is_not_undoable() {
        let mut state = DomainState::new();
        let id = state
            .create(
                "Dated",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let depth = state.undo_len();
        let events = state.get(id).expect("task").history.len();
        let dated = |title: &str, day: &str| TaskEdit {
            title: Some(title.into()),
            due: Some(Some(day.into())),
            ..TaskEdit::default()
        };
        state
            .edit_task(id, &dated("Renamed", "2026-11-30"))
            .expect("edit");
        let task = state.get(id).expect("task");
        assert_eq!(task.due.as_deref(), Some("2026-11-30"));
        assert_eq!(task.history.len(), events + 1, "one event for the save");
        assert_eq!(
            task.history
                .last()
                .and_then(|event| event.detail.as_ref())
                .map(|d| d.fields.clone()),
            Some(vec![EditedField::Title, EditedField::Due])
        );
        assert_eq!(state.undo_len(), depth);
        assert!(matches!(
            state.edit_task(id, &dated("Again", "2026-13-01")),
            Err(DomainError::InvalidDue(DueError::NoSuchDay))
        ));
        assert_eq!(state.get(id).expect("task").title, "Renamed");
    }

    #[test]
    fn board_due_formats_compact_month_day_with_year_only_when_different_and_marks_past_overdue() {
        let today = CalendarDay {
            year: 2026,
            month: 3,
            day: 15,
        };
        // Same year: future, today (still `due`, not `overdue`), single-digit day, and overdue.
        assert_eq!(
            format_board_due("2026-03-20", today).as_deref(),
            Some("due Mar 20")
        );
        assert_eq!(
            format_board_due("2026-03-15", today).as_deref(),
            Some("due Mar 15")
        );
        assert_eq!(
            format_board_due("2026-04-05", today).as_deref(),
            Some("due Apr 5")
        );
        assert_eq!(
            format_board_due("2026-03-14", today).as_deref(),
            Some("overdue Mar 14")
        );
        assert_eq!(
            format_board_due("2026-01-01", today).as_deref(),
            Some("overdue Jan 1")
        );
        // Different year: appends 4-digit year for both future and overdue.
        assert_eq!(
            format_board_due("2027-06-15", today).as_deref(),
            Some("due Jun 15 2027")
        );
        assert_eq!(
            format_board_due("2025-12-20", today).as_deref(),
            Some("overdue Dec 20 2025")
        );
        // Leap day and invalid dates.
        assert_eq!(
            format_board_due("2028-02-29", today).as_deref(),
            Some("due Feb 29 2028")
        );
        assert_eq!(format_board_due("2026-02-29", today), None);
        assert_eq!(format_board_due("not-a-date", today), None);
    }

    #[test]
    fn utc_calendar_conversion_handles_epoch_leap_days_and_year_boundaries() {
        assert_eq!(
            CalendarDay::utc_from_unix_secs(0),
            CalendarDay {
                year: 1970,
                month: 1,
                day: 1,
            }
        );
        // 2024-02-29 12:00:00 UTC
        assert_eq!(
            CalendarDay::utc_from_unix_secs(1_709_208_000),
            CalendarDay {
                year: 2024,
                month: 2,
                day: 29,
            }
        );
        // 2026-12-31 23:59:59 UTC -> 2027-01-01 00:00:00 UTC
        assert_eq!(
            CalendarDay::utc_from_unix_secs(1_798_761_599),
            CalendarDay {
                year: 2026,
                month: 12,
                day: 31,
            }
        );
        assert_eq!(
            CalendarDay::utc_from_unix_secs(1_798_761_600),
            CalendarDay {
                year: 2027,
                month: 1,
                day: 1,
            }
        );
        // Pre-epoch: 1969-12-31 23:59:59 UTC
        assert_eq!(
            CalendarDay::utc_from_unix_secs(-1),
            CalendarDay {
                year: 1969,
                month: 12,
                day: 31,
            }
        );
    }
}
