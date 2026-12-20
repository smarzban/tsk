use super::{format_age, take_age_change};
use std::time::{Duration, Instant, SystemTime};

/// How long after now the soonest painted age changes, after painting `ages`.
fn next_change(ages: &[Duration]) -> Duration {
    let now = SystemTime::now();
    let _ = take_age_change();
    let start = Instant::now();
    for age in ages {
        format_age(now, now - *age);
    }
    take_age_change()
        .expect("an age was painted")
        .duration_since(start)
}

#[test]
fn a_painted_age_asks_for_a_frame_when_its_label_next_changes() {
    let near = |got: Duration, want: Duration| {
        let off = got.abs_diff(want);
        assert!(off < Duration::from_millis(100), "{got:?} vs {want:?}");
    };
    near(
        next_change(&[Duration::from_millis(5_250)]),
        Duration::from_millis(750),
    );
    near(
        next_change(&[Duration::from_secs(61)]),
        Duration::from_secs(59),
    );
    near(
        next_change(&[Duration::from_secs(3_600)]),
        Duration::from_secs(3_600),
    );
    near(
        next_change(&[Duration::from_secs(90_000)]),
        Duration::from_secs(82_800),
    );
    // The soonest of several wins.
    near(
        next_change(&[Duration::from_secs(4_000), Duration::from_secs(125)]),
        Duration::from_secs(55),
    );
    let _ = format_age(SystemTime::now(), SystemTime::now());
    assert!(take_age_change().is_some());
    assert!(take_age_change().is_none(), "taking clears it");
}
