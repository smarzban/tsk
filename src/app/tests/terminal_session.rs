use crate::app::terminal::*;
use std::cell::RefCell;
use std::io;
use std::rc::Rc;

#[test]
fn restores_raw_mode_before_leaving_alt_screen_on_normal_drop() {
    let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let e1 = Rc::clone(&events);
    let e2 = Rc::clone(&events);
    let e3 = Rc::clone(&events);
    let e4 = Rc::clone(&events);
    {
        let mut session = TerminalSession::enter_with(
            || {
                e1.borrow_mut().push("enable_raw");
                Ok(())
            },
            || {
                e2.borrow_mut().push("enter_alt");
                Ok(())
            },
            || Ok(42usize),
            || {
                e3.borrow_mut().push("disable_raw");
                Ok(())
            },
            || {
                e4.borrow_mut().push("leave_alt");
                Ok(())
            },
            |_, _| panic!("unexpected restore error"),
            false,
        )
        .expect("enter session");
        assert_eq!(*session.terminal_mut(), 42);
    }
    assert_eq!(
        *events.borrow(),
        vec!["enable_raw", "enter_alt", "disable_raw", "leave_alt"]
    );
}

#[test]
fn restores_terminal_on_panic_unwind() {
    let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let e1 = Rc::clone(&events);
    let e2 = Rc::clone(&events);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _session = TerminalSession::enter_with(
            || Ok(()),
            || Ok(()),
            || Ok(()),
            || {
                e1.borrow_mut().push("disable_raw");
                Ok(())
            },
            || {
                e2.borrow_mut().push("leave_alt");
                Ok(())
            },
            |_, _| {},
            false,
        )
        .expect("enter session");
        panic!("boom");
    }));
    assert!(result.is_err());
    assert_eq!(*events.borrow(), vec!["disable_raw", "leave_alt"]);
}

#[test]
fn partial_init_failure_only_undoes_completed_steps() {
    let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let e1 = Rc::clone(&events);
    let e2 = Rc::clone(&events);
    let err = TerminalSession::enter_with(
        || Ok(()),
        || Err(io::Error::other("alt failed")),
        || Ok(()),
        || {
            e1.borrow_mut().push("disable_raw");
            Ok(())
        },
        || {
            e2.borrow_mut().push("leave_alt");
            Ok(())
        },
        |_, _| {},
        false,
    );
    assert!(err.is_err());
    assert_eq!(*events.borrow(), vec!["disable_raw"]);

    events.borrow_mut().clear();
    let e3 = Rc::clone(&events);
    let e4 = Rc::clone(&events);
    let err = TerminalSession::enter_with(
        || Ok(()),
        || Ok(()),
        || Err::<(), _>(io::Error::other("terminal failed")),
        || {
            e3.borrow_mut().push("disable_raw");
            Ok(())
        },
        || {
            e4.borrow_mut().push("leave_alt");
            Ok(())
        },
        |_, _| {},
        false,
    );
    assert!(err.is_err());
    assert_eq!(*events.borrow(), vec!["disable_raw", "leave_alt"]);
}

#[test]
fn disable_raw_error_still_leaves_alt_screen_and_reports_both() {
    let reported = Rc::new(RefCell::new(Vec::<String>::new()));
    let r = Rc::clone(&reported);
    let left_alt = Rc::new(RefCell::new(false));
    let l = Rc::clone(&left_alt);
    restore_terminal_with(
        || Err(io::Error::other("raw err")),
        || {
            *l.borrow_mut() = true;
            Err(io::Error::other("alt err"))
        },
        |step, err| r.borrow_mut().push(format!("{step}: {err}")),
    );
    assert!(*left_alt.borrow());
    assert_eq!(
        *reported.borrow(),
        vec![
            "disable raw mode: raw err",
            "leave alternate screen: alt err"
        ]
    );
}

#[test]
fn track_global_is_thread_scoped_and_hook_restore_makes_drop_noop() {
    // Case 1: another thread cannot claim this session, so normal Drop restores once.
    let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let e1 = Rc::clone(&events);
    let e2 = Rc::clone(&events);
    {
        let _session = TerminalSession::enter_with(
            || Ok(()),
            || Ok(()),
            || Ok(()),
            || {
                e1.borrow_mut().push("disable_raw");
                Ok(())
            },
            || {
                e2.borrow_mut().push("leave_alt");
                Ok(())
            },
            |_, _| panic!("unexpected restore error"),
            true,
        )
        .expect("enter session");
        let other_claimed = std::thread::spawn(take_live_terminal_for_current_thread)
            .join()
            .expect("join thread");
        assert!(!other_claimed);
    }
    assert_eq!(*events.borrow(), vec!["disable_raw", "leave_alt"]);

    // Case 2: once the current thread's panic hook claims the slot, Drop is a no-op.
    events.borrow_mut().clear();
    let e3 = Rc::clone(&events);
    let e4 = Rc::clone(&events);
    {
        let _session = TerminalSession::enter_with(
            || Ok(()),
            || Ok(()),
            || Ok(()),
            || {
                e3.borrow_mut().push("disable_raw");
                Ok(())
            },
            || {
                e4.borrow_mut().push("leave_alt");
                Ok(())
            },
            |_, _| panic!("unexpected restore error"),
            true,
        )
        .expect("enter session");
        assert!(take_live_terminal_for_current_thread());
        assert!(!take_live_terminal_for_current_thread());
    }
    assert!(events.borrow().is_empty());
}
