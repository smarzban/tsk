//! Compact relative ages and the next-change clock that wakes idle board frames.

use std::time::{Duration, SystemTime};

pub fn format_age(now: SystemTime, then: SystemTime) -> String {
    let age = now.duration_since(then).unwrap_or_default();
    let secs = age.as_secs();
    note_age_change(age);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

thread_local! {
    /// The soonest moment an age painted since the last [`take_age_change`] reads differently.
    static NEXT_AGE_CHANGE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// Record that a time-dependent label painted on this frame will change after `wait`.
pub fn note_change_in(wait: Duration) {
    let at = std::time::Instant::now() + wait;
    NEXT_AGE_CHANGE.with(|cell| {
        if cell.get().is_none_or(|soonest| at < soonest) {
            cell.set(Some(at));
        }
    });
}

/// Record when `age`, as [`format_age`] prints it, next changes: the next second under a
/// minute, the next whole minute under an hour, and so on.
fn note_age_change(age: Duration) {
    let secs = age.as_secs();
    let unit = match secs {
        0..60 => 1,
        60..3600 => 60,
        3600..86400 => 3600,
        _ => 86400,
    };
    let next = Duration::from_secs((secs / unit + 1) * unit);
    note_change_in(next.saturating_sub(age));
}

/// Take the soonest moment a painted age changes, clearing it for the next frame. The board
/// loop repaints an idle frame then, so `5s` keeps counting without a paint every tick.
pub fn take_age_change() -> Option<std::time::Instant> {
    NEXT_AGE_CHANGE.with(std::cell::Cell::take)
}
