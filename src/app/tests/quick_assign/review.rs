use super::*;

/// A sent-back review round lands on the PAPER TRAIL: Tab past `+ step` reaches the collapsed
/// heading, Enter (resolved at the keyboard boundary) expands the trail, Tab selects the
/// round and Enter expands it in place and folds it again; bare `g` collapses the trail
/// without touching the store.
#[test]
fn enter_on_a_paper_trail_record_expands_it_in_place() {
    let temp = Temp::new("paper-trail", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["trail me"]);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    domain
        .set_status(ids[0], HumanStatus::Started)
        .expect("send back");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    let none = KeyModifiers::NONE;
    // `+ step`, then the collapsed heading.
    for _ in 0..2 {
        page_key(
            &temp,
            &mut domain,
            &mut model,
            &mut host,
            KeyCode::Tab,
            none,
        );
    }
    assert_eq!(
        model.block_target(),
        Some(crate::ui::board::BlockTarget::TrailHeading)
    );
    let (screen, _) = board_screen(&model, 90, 40);
    assert!(!screen.contains("review round 1"), "collapsed: {screen}");
    let expand = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Enter,
        none,
    );
    assert_eq!(expand, BoardIntent::ToggleTrail);
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Tab,
        none,
    );
    assert_eq!(
        model.block_target(),
        Some(crate::ui::board::BlockTarget::Trail(0))
    );
    let enter = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Enter,
        none,
    );
    assert_eq!(enter, BoardIntent::ToggleTrailRecord(None));
    let (screen, _) = board_screen(&model, 90, 40);
    assert!(
        screen.contains("review round 1 · sent back · you"),
        "{screen}"
    );
    assert!(screen.contains("○ tests pass"), "{screen}");
    assert!(screen.contains("done   built the card"), "{screen}");
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Enter,
        none,
    );
    let (screen, _) = board_screen(&model, 90, 40);
    assert!(!screen.contains("done   built the card"), "{screen}");
    assert_eq!(
        model.input_mode(),
        BoardInputMode::TaskPage,
        "the page stays open"
    );

    let before = temp.store.load().expect("load");
    let g = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('g'),
        none,
    );
    assert_eq!(g, BoardIntent::ToggleTrail);
    assert!(!crate::ui::board::board_intent_may_persist(&model, &g));
    assert_eq!(temp.store.load().expect("reload").tasks(), before.tasks());
    let (screen, _) = board_screen(&model, 90, 40);
    assert!(!screen.contains("review round 1"), "collapsed: {screen}");
    assert_eq!(
        model.block_target(),
        Some(crate::ui::board::BlockTarget::TrailHeading),
        "the hidden record hands its selection to the heading"
    );
    assert_eq!(
        board_keyboard_intent(
            &model,
            BoardInputMode::TaskPage,
            KeyEvent::new(KeyCode::Char('a'), none)
        ),
        None,
        "bare a is free again"
    );
}

/// Enter on a check cycles it open → passed → failed → open in its own row, and the cursor
/// never moves. Passed checks fold into the `N passed ▸` line only when the page is next
/// painted fresh; Enter on that line unfolds it (`▾`) so a folded check can be cycled again.
#[test]
fn enter_cycles_checks_in_place_and_passed_checks_fold_on_return() {
    use crate::domain::CheckState::{Failed, Open, Passed};
    use crate::ui::board::BlockTarget::{Check, Heading, PassedFold};
    let temp = Temp::new("review-checks", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        &["tests pass", "no flicker"],
    );
    let mut host = fake_host(&temp);
    let none = KeyModifiers::NONE;
    let key = |domain: &mut DomainState,
               model: &mut BoardModel,
               host: &mut FakeHost,
               code: KeyCode| { page_key(&temp, domain, model, host, code, none) };
    // The page opens on the first unmarked check; Shift+Tab before it reaches the top line.
    assert_eq!(model.block_target(), Some(Check(0)));
    key(&mut domain, &mut model, &mut host, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(Heading));
    key(&mut domain, &mut model, &mut host, KeyCode::Tab);
    assert_eq!(model.block_target(), Some(Check(0)));

    let enter = key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(enter, BoardIntent::CycleCheck);
    assert_eq!(checks_of(&domain, ids[0]), [Passed, Open]);
    assert_eq!(
        checks_of(&temp.store.load().expect("reload"), ids[0]),
        [Passed, Open],
        "the check is durable"
    );
    assert_eq!(model.block_target(), Some(Check(0)), "the cursor stays");
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(
        screen.contains("✓ tests pass"),
        "passed in place:\n{screen}"
    );
    assert!(!screen.contains("passed ▸"), "{screen}");
    let at = |screen: &str, text: &str| {
        screen
            .find(text)
            .unwrap_or_else(|| panic!("{text}:\n{screen}"))
    };
    assert!(at(&screen, "✓ tests pass") < at(&screen, "○ no flicker"));

    key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(checks_of(&domain, ids[0]), [Failed, Open]);
    assert_eq!(model.block_target(), Some(Check(0)), "the cursor stays");
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(at(&screen, "✗ tests pass") < at(&screen, "○ no flicker"));
    key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(checks_of(&domain, ids[0]), [Open, Open], "failed → open");
    assert_eq!(model.block_target(), Some(Check(0)));
    key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(checks_of(&domain, ids[0]), [Passed, Open]);
    key(&mut domain, &mut model, &mut host, KeyCode::Tab);
    assert_eq!(
        model.block_target(),
        Some(Check(1)),
        "the ring keeps page order"
    );

    // Leave the page and come back: the passed check is folded now.
    key(&mut domain, &mut model, &mut host, KeyCode::Esc);
    assert_ne!(
        model.input_mode(),
        BoardInputMode::TaskPage,
        "left the page"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(screen.contains("1 passed ▸"), "{screen}");
    assert!(!screen.contains("tests pass"), "{screen}");
    assert!(at(&screen, "○ no flicker") < at(&screen, "1 passed ▸"));
    assert_eq!(
        model.block_target(),
        Some(Check(1)),
        "the page reopens on the first unmarked check"
    );
    key(&mut domain, &mut model, &mut host, KeyCode::Tab);
    assert_eq!(model.block_target(), Some(PassedFold));

    let enter = key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(enter, BoardIntent::TogglePassedChecks);
    assert_eq!(model.block_target(), Some(PassedFold));
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(screen.contains("1 passed ▾"), "{screen}");
    assert!(screen.contains("✓ tests pass"), "{screen}");
    key(&mut domain, &mut model, &mut host, KeyCode::Tab);
    assert_eq!(model.block_target(), Some(Check(0)));
    key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(checks_of(&domain, ids[0]), [Failed, Open]);
    assert_eq!(model.block_target(), Some(Check(0)), "the cursor stays");
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(
        at(&screen, "1 passed ▾") < at(&screen, "✗ tests pass"),
        "failed under the open fold, in place:\n{screen}"
    );

    // Folding paints the fold fresh: the failed check leaves it.
    key(&mut domain, &mut model, &mut host, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(PassedFold));
    key(&mut domain, &mut model, &mut host, KeyCode::Enter);
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(screen.contains("✗ tests pass"), "{screen}");
    assert!(!screen.contains("passed ▸"), "{screen}");
    assert_eq!(
        model.block_target(),
        Some(Check(0)),
        "the fold line went away; the cursor rests on the check that left it"
    );
    let (screen, _) = board_screen(&model, 90, 30);
    let selected = screen
        .lines()
        .find(|line| line.starts_with('▸'))
        .unwrap_or_else(|| panic!("a painted selection:\n{screen}"));
    assert!(selected.contains("✗ tests pass"), "{selected}");
    key(&mut domain, &mut model, &mut host, KeyCode::Tab);
    assert_eq!(
        model.block_target(),
        Some(Check(1)),
        "Tab walks on in order"
    );
    assert_eq!(host.prompts, [], "checks never send anything");
}

/// A review round that arrives on an open page takes its fold then; a refresh that marks the
/// selected check passed elsewhere keeps its row and the selection until the page is left.
#[test]
fn a_review_arriving_on_an_open_page_freezes_its_fold() {
    use crate::domain::CheckState::{Open, Passed};
    use crate::ui::board::BlockTarget::{Check, Heading};
    let temp = Temp::new("review-arrives", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    let mut other = temp.store.load().expect("load");
    let checks = vec!["tests pass".to_string(), "no flicker".to_string()];
    other
        .review(
            ids[0],
            crate::domain::ReviewDraft::from_input(
                Some("built the card"),
                &checks,
                Some("docs"),
                Default::default(),
            )
            .expect("draft"),
            "builder",
        )
        .expect("review");
    temp.store.reload_merge_save(&mut other).expect("save");
    domain = temp.store.load().expect("reload");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    let none = KeyModifiers::NONE;
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Tab,
        none,
    );
    assert_eq!(model.block_target(), Some(Heading));
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Tab,
        none,
    );
    assert_eq!(model.block_target(), Some(Check(0)));

    other.set_check(ids[0], 0, Passed).expect("pass");
    temp.store.reload_merge_save(&mut other).expect("save");
    domain = temp.store.load().expect("reload");
    model.sync_from_domain(&domain);
    assert_eq!(checks_of(&domain, ids[0]), [Passed, Open]);
    assert_eq!(model.block_target(), Some(Check(0)), "the selection holds");
    let (screen, _) = board_screen(&model, 90, 30);
    let selected = screen
        .lines()
        .find(|line| line.starts_with('▸'))
        .unwrap_or_else(|| panic!("a painted selection:\n{screen}"));
    assert!(selected.contains("✓ tests pass"), "{selected}\n{screen}");
    assert!(!screen.contains("passed ▸"), "{screen}");

    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(screen.contains("1 passed ▸"), "{screen}");
    assert!(!screen.contains("tests pass"), "{screen}");
}

/// The REVIEW section leads the page: the row's live line on top, done and next as plain
/// text, the `Check` list, then the dim action line above the rule and the notes. No round
/// number and no field labels anywhere.
#[test]
fn the_review_section_leads_the_task_page() {
    let temp = Temp::new("review-page", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    domain
        .edit(
            ids[0],
            "review me",
            Some("see PR #41 for the diff".into()),
            TaskScope::Project {
                path: PROJECT.into(),
            },
            None,
        )
        .expect("notes");
    temp.store.reload_merge_save(&mut domain).expect("save");
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    let (screen, _) = board_screen(&model, 100, 30);
    let live = crate::ui::render::live_line(
        domain.get(ids[0]).expect("task"),
        domain.tasks(),
        model.now(),
    )
    .expect("live line");
    assert!(live.starts_with("@builder needs your review"), "{live}");
    let at = |text: &str| {
        screen
            .find(text)
            .unwrap_or_else(|| panic!("{text}:\n{screen}"))
    };
    assert!(at(&live) < at("built the card"));
    assert!(at("built the card") < at("docs"));
    assert!(at("docs") < at("Check"));
    assert!(at("Check") < at("○ tests pass"));
    assert!(
        screen
            .lines()
            .any(|line| line.starts_with("▸  ○ tests pass")),
        "the first unmarked check is selected:\n{screen}"
    );
    assert!(
        at("○ tests pass")
            < at("tab next field · enter cycle check · r feedback · ctrl+s send back")
    );
    assert!(at("ctrl+d approve") < at("w waiting on"));
    assert!(at("w waiting on") < at("see PR #41 for the diff"));
    for gone in ["REVIEW", "round", "done   ", "next   "] {
        assert!(!screen.contains(gone), "{gone}:\n{screen}");
    }
}

/// The REVIEW section paints at 40 and 120 columns: the heading and the fold line stay,
/// long text wraps instead of truncating.
#[test]
fn the_review_section_paints_narrow_and_wide() {
    use crate::domain::CheckState::Passed;
    let temp = Temp::new("review-widths", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        &["a check long enough to wrap at forty columns for sure", "b"],
    );
    domain.set_check(ids[0], 1, Passed).expect("pass");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let (screen, _) = board_screen(&model, 120, 30);
    assert!(
        screen.contains("✓ b") && !screen.contains("passed ▸"),
        "a check passed while the page is open keeps its row:\n{screen}"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    for width in [40, 120] {
        let (screen, _) = board_screen(&model, width, 30);
        assert!(screen.contains("needs your review"), "{width}:\n{screen}");
        assert!(screen.contains("1 passed ▸"), "{width}:\n{screen}");
        assert!(screen.contains("wrap"), "{width}:\n{screen}");
        assert!(
            screen.contains("for sure"),
            "wrapped, not cut ({width}):\n{screen}"
        );
    }
}

/// The REVIEW section at 40 and 110 columns with every check state, the fold and a thread:
/// `✓`/`✗`/`○` under a small `Check` heading, `N passed ▸`, feedback as `name · age` in a
/// fixed column, the action line last. Text wraps, never truncates.
#[test]
fn the_review_section_paints_every_check_state_the_fold_and_feedback() {
    use crate::domain::CheckState::{Failed, Passed};
    let temp = Temp::new("review-states", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        &[
            "A works",
            "B works on an empty input string",
            "C works",
            "D works",
        ],
    );
    for (index, state) in [(0, Passed), (1, Failed), (3, Passed)] {
        domain.set_check(ids[0], index, state).expect("mark");
        temp.store.reload_merge_save(&mut domain).expect("save");
    }
    crate::domain::acting_as("builder", || {
        domain
            .reply(
                ids[0],
                "B is fixed on my side, have another look.",
                "builder",
            )
            .expect("agent note");
    });
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .reply(
            ids[0],
            "B still fails on an empty string.",
            crate::domain::OWNER,
        )
        .expect("feedback");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert_eq!(
        model.block_target(),
        Some(crate::ui::board::BlockTarget::Check(2)),
        "the first unmarked check"
    );
    for width in [40u16, 110] {
        let (screen, _) = board_screen(&model, width, 50);
        let section: Vec<&str> = screen
            .lines()
            .take_while(|line| !line.contains("no notes yet"))
            .map(|line| line.trim_end_matches(['▌', ' ']))
            .collect();
        let joined = section.join("\n");
        assert!(!joined.contains('…'), "{width}:\n{joined}");
        let at = |text: &str| {
            joined
                .find(text)
                .unwrap_or_else(|| panic!("{text} ({width}):\n{joined}"))
        };
        assert!(at("needs your review") < at("built the card"));
        assert!(at("  Check\n") < at("   ✗ B works"));
        assert!(at("   ✗ B works") < at("▸  ○ C works"));
        assert!(at("▸  ○ C works") < at("   2 passed ▸"));
        assert!(at("   2 passed ▸") < at("builder · "));
        assert!(at("builder · ") < at("you · "));
        assert!(at("you · ") < at("tab next field · enter cycle check"));
        assert!(at("w waiting on\n  ───") > at("tab next"));
        assert!(!joined.contains("A works"), "folded: {joined}");
        let builder = section
            .iter()
            .find(|line| line.starts_with("  builder · "))
            .expect("builder row");
        let you = section
            .iter()
            .find(|line| line.starts_with("  you · "))
            .expect("your row");
        assert_eq!(
            builder.find("B is"),
            you.find("B still"),
            "{width}:\n{joined}"
        );
        let words: Vec<&str> = joined.split_whitespace().collect();
        for tail in [
            ["another", "look."],
            ["empty", "string."],
            ["input", "string"],
        ] {
            assert!(
                words.windows(2).any(|pair| pair == tail),
                "{tail:?} ({width}):\n{joined}"
            );
        }
    }
}

/// A review page opens on its first unmarked check. All marked: on the first check shown (a
/// failed one); all passed and folded: on the `N passed` line, never a hidden check.
#[test]
fn a_review_page_opens_on_its_first_unmarked_check() {
    use crate::domain::CheckState::{Failed, Passed};
    use crate::ui::board::BlockTarget::{Check, PassedFold};
    let temp = Temp::new("review-initial", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(&temp, &mut domain, &mut model, ids[0], &["a", "b", "c"]);
    assert_eq!(model.block_target(), Some(Check(0)));
    let reopen = |domain: &mut DomainState, model: &mut BoardModel| {
        temp.store.reload_merge_save(domain).expect("save");
        model.sync_from_domain(domain);
        apply_intent(domain, model, BoardIntent::CloseLayer, None).expect("close");
        apply_intent(domain, model, BoardIntent::OpenTaskPage, None).expect("page");
    };
    for (index, state) in [(0, Passed), (1, Passed)] {
        domain.set_check(ids[0], index, state).expect("mark");
        temp.store.reload_merge_save(&mut domain).expect("save");
    }
    domain.set_check(ids[0], 2, Failed).expect("c");
    reopen(&mut domain, &mut model);
    assert_eq!(
        model.block_target(),
        Some(Check(2)),
        "all marked: the failed one"
    );
    domain.set_check(ids[0], 2, Passed).expect("c");
    reopen(&mut domain, &mut model);
    assert_eq!(
        model.block_target(),
        Some(PassedFold),
        "all passed: the fold line"
    );
    let (screen, _) = board_screen(&model, 90, 30);
    assert!(
        screen.lines().any(|line| line.starts_with("▸  3 passed ▸")),
        "{screen}"
    );
    // A blocked page opens with nothing selected.
    let temp = Temp::new("blocked-initial", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["blocked"]);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert_eq!(model.block_target(), None);
}

/// `ctrl+s` on a blocked page is the reply box's `ctrl+s` on an empty box: it unblocks. On
/// a review page it sends the round back, which needs a failed check: without one the box
/// opens and says so; with one the task goes back to work.
#[test]
fn ctrl_s_on_the_page_unblocks_or_sends_the_review_back() {
    let temp = Temp::new("page-ctrl-s", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["blocked", "in review"]);
    let mut host = fake_host(&temp);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    let intent = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(intent, BoardIntent::PageReplyUnblock);
    let saved = temp.store.load().expect("load");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Ready);
    assert!(saved.get(ids[0]).expect("task").block.is_none());
    assert_eq!(
        model.input_mode(),
        BoardInputMode::TaskPage,
        "no box left open"
    );

    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");
    review_page(&temp, &mut domain, &mut model, ids[1], &["tests pass"]);
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(
        screen.contains("type feedback or fail a check first"),
        "{screen}"
    );
    assert_eq!(
        temp.store
            .load()
            .expect("load")
            .get(ids[1])
            .expect("task")
            .status,
        HumanStatus::Review
    );
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Esc,
        KeyModifiers::NONE,
    );
    // Fail the selected check, then ctrl+s sends the round back.
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Enter,
        KeyModifiers::NONE,
    );
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Enter,
        KeyModifiers::NONE,
    );
    assert_eq!(
        checks_of(&domain, ids[1]),
        [crate::domain::CheckState::Failed]
    );
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(
        temp.store
            .load()
            .expect("load")
            .get(ids[1])
            .expect("task")
            .status,
        HumanStatus::Started
    );
    // Off the section (no block or review) ctrl+s stays the task's primary verb.
    assert_eq!(
        board_keyboard_intent(
            &model,
            BoardInputMode::TaskPage,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
        ),
        Some(BoardIntent::PrimaryVerb)
    );
}

/// A click on a check selects and cycles it; a click on the `N passed` line unfolds it. On
/// a review page number keys are inert.
#[test]
fn a_click_cycles_a_check_and_number_keys_are_inert_on_a_review_page() {
    use crate::domain::CheckState::{Open, Passed};
    let temp = Temp::new("review-click", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(&temp, &mut domain, &mut model, ids[0], &["a", "b"]);
    let mut host = fake_host(&temp);
    let area = ratatui_core::layout::Rect::new(0, 0, 90, 30);
    let _ = board_screen(&model, 90, 30);
    let hits = crate::ui::board::board_hit_map(area, &model);
    let second = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::PageCheck(1))
        .expect("check b is clickable");
    let click = crate::ui::mouse::left_click(second.area.x + 4, second.area.y);
    let intent = crate::ui::mouse::map_board_mouse(&model, &hits, click).expect("click");
    assert_eq!(intent, BoardIntent::ClickCheck(1));
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(checks_of(&domain, ids[0]), [Open, Passed]);
    assert_eq!(
        checks_of(&temp.store.load().expect("load"), ids[0]),
        [Open, Passed]
    );
    assert_eq!(
        model.block_target(),
        Some(crate::ui::board::BlockTarget::Check(1))
    );

    let digit = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('1'),
        KeyModifiers::NONE,
    );
    assert_eq!(digit, BoardIntent::PickOption(0));
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage, "no box opens");
}

/// At 40 columns a wide thread column (an edited reply) leaves the feedback box narrower
/// than its empty hint: the hint wraps beside the column instead of being cut.
#[test]
fn the_empty_feedback_hint_wraps_at_40_columns() {
    let temp = Temp::new("review-hint", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    review_page(&temp, &mut domain, &mut model, ids[0], &["a"]);
    domain
        .reply(ids[0], "first", crate::domain::OWNER)
        .expect("feedback");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain.edit_reply(ids[0], 0, "first, edited").expect("edit");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('r'),
        KeyModifiers::NONE,
    );
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    let (screen, _) = board_screen(&model, 40, 40);
    let rows: Vec<&str> = screen
        .lines()
        .skip_while(|line| !line.contains("you · ") || !line.contains("edited"))
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .collect();
    let column = rows
        .first()
        .and_then(|row| row.find("feedback"))
        .unwrap_or_else(|| panic!("the hint beside the column:\n{screen}"));
    assert!(rows.len() > 1, "the hint wraps:\n{screen}");
    let hint: Vec<&str> = rows.iter().map(|row| row[column..].trim_end()).collect();
    assert_eq!(hint.join(" "), "feedback to @builder…", "{screen}");
    assert!(!screen.contains("feedback to @buil\n"), "{screen}");
}

/// The page's Tab ring wraps both ways and never passes through no selection or into the
/// task edit: Shift+Tab before the top line lands on the PAPER TRAIL heading (or its last
/// record while expanded), and Tab past that comes back to the top line. A blocked page,
/// which opens with nothing selected, wraps the same way.
#[test]
fn shift_tab_on_the_top_line_wraps_to_the_last_stop() {
    use crate::ui::board::BlockTarget::{Check, Heading, Trail, TrailHeading};
    let temp = Temp::new("ring-wrap", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me", "blocked"]);
    let mut host = fake_host(&temp);
    let mut key = |domain: &mut DomainState, model: &mut BoardModel, code: KeyCode| {
        let modifiers = if code == KeyCode::BackTab {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        page_key(&temp, domain, model, &mut host, code, modifiers);
        assert!(!model.task_editing(), "the ring never starts an edit");
        assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    };
    let add_selected =
        |model: &BoardModel| model.block_target().is_none() && !model.stored_step_selected();
    // Review: top line · check · + step · trail heading, round and round.
    review_page(&temp, &mut domain, &mut model, ids[0], &["a"]);
    assert_eq!(model.block_target(), Some(Check(0)));
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(Heading));
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(
        model.block_target(),
        Some(TrailHeading),
        "wraps to the last stop"
    );
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert!(add_selected(&model), "then + step");
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(Check(0)));
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(Heading));
    key(&mut domain, &mut model, KeyCode::BackTab);
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(
        model.block_target(),
        Some(Heading),
        "Tab on the last stop wraps"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");

    // Blocked, with a closed block on the trail; the page opens with nothing selected.
    blocked_row(&temp, &mut domain, &mut model, ids[1]);
    domain
        .set_status(ids[1], HumanStatus::Started)
        .expect("unblock");
    temp.store.reload_merge_save(&mut domain).expect("save");
    blocked_row(&temp, &mut domain, &mut model, ids[1]);
    // `blocked_row` selects the row twice within the double-click window, which opens it.
    if model.input_mode() != BoardInputMode::TaskPage {
        apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    }
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert_eq!(model.block_target(), None);
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(TrailHeading));
    key(&mut domain, &mut model, KeyCode::Enter);
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(model.block_target(), Some(Trail(0)));
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(
        model.block_target(),
        Some(Heading),
        "Tab past the last record wraps"
    );
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(
        model.block_target(),
        Some(Trail(0)),
        "Shift+Tab wraps to the expanded trail's last record"
    );
}

/// The feedback box's keys: Esc discards, Shift+Enter stores and stays in review, and
/// neither sends anything.
#[test]
fn the_feedback_box_saves_without_sending_and_cancels() {
    let temp = Temp::new("review-feedback-save", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    let r = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('r'),
        KeyModifiers::NONE,
    );
    assert_eq!(r, BoardIntent::BeginReply);
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    assert!(model.reply_is_feedback());
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(screen.contains("feedback to @builder…"), "{screen}");
    assert!(
        screen.contains("ctrl+s send back") && screen.contains("ctrl+d approve"),
        "{screen}"
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("drop me".into()),
        None,
    )
    .expect("type");
    let esc = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Esc,
        KeyModifiers::NONE,
    );
    assert_eq!(esc, BoardIntent::CancelEdit);
    assert_eq!(model.reply_draft(), None);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);

    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("looks close".into()),
        None,
    )
    .expect("type");
    let save = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Enter,
        KeyModifiers::SHIFT,
    );
    assert_eq!(save, BoardIntent::ReplySave);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(
        task.status,
        HumanStatus::Review,
        "shift+enter stays in review"
    );
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("looks close"));
    assert_eq!(model.reply_draft(), None, "the box closed on landing");
    assert_eq!(host.prompts, [], "shift+enter never sends");
    // The round is still yours to decide: the live line keeps saying so after you reply.
    let live = crate::ui::render::live_line(task, saved.tasks(), std::time::SystemTime::now())
        .expect("live line");
    assert!(live.contains("needs your review"), "{live}");
}

/// `ctrl+s` sends the review back: the round closes as sent back, the task starts, and the
/// running agent gets every feedback entry of the round, oldest first (one saved earlier
/// with `Shift+Enter`, then the box's), plus the failed checks, once. A deleted entry is
/// skipped.
#[test]
fn ctrl_s_sends_back_with_the_failed_checks_to_the_running_agent() {
    use crate::domain::CheckState::{Failed, Passed};
    let temp = Temp::new("review-send-back", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    review_page(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        &["tests pass", "no flicker", "docs build"],
    );
    for (index, state) in [(0, Passed), (1, Failed), (2, Failed)] {
        domain.set_check(ids[0], index, state).expect("check");
        temp.store.reload_merge_save(&mut domain).expect("save");
    }
    model.sync_from_domain(&domain);
    // Feedback saved earlier in the round goes out with the send-back; a deleted one and
    // an agent's own reply do not.
    domain
        .reply(ids[0], "earlier note", crate::domain::OWNER)
        .expect("note");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let dropped = domain
        .reply(ids[0], "dropped note", crate::domain::OWNER)
        .expect("note");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain.delete_reply(ids[0], dropped).expect("delete");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .reply(ids[0], "agent aside", "builder")
        .expect("agent");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("fix the flicker".into()),
        None,
    )
    .expect("type");
    let send = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(send, BoardIntent::ReplySaveUnblock);
    assert_eq!(host.ran, 0, "a running agent is not relaunched");
    assert_eq!(
        host.prompts,
        [(
            "w0:p1".to_string(),
            "[tsk T1 sent back] 1. earlier note\n2. fix the flicker\n\
             Failed checks: no flicker; docs build"
                .to_string()
        )]
    );
    assert_eq!(
        model.message(),
        Some("started · 2 feedback entries sent to @builder")
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert_eq!(task.block, None);
    let closed = task.past_blocks.last().expect("closed round");
    assert_eq!(closed.round, 1);
    assert_eq!(closed.resolution, Some(crate::domain::Resolution::SentBack));
    assert_eq!(
        closed.replies.last().map(|reply| reply.text.as_str()),
        Some("fix the flicker")
    );

    // The agent sets review again: round 2 opens, round 1 stays in history.
    domain = temp.store.load().expect("reload");
    domain
        .set_status_by(ids[0], HumanStatus::Review, "builder")
        .expect("review again");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.block.as_ref().map(|round| round.round), Some(2));
    assert_eq!(task.past_blocks.len(), 1);
}

/// `ctrl+s` on an unassigned review still sends it back to started, with nothing to send.
#[test]
fn sending_back_an_unassigned_review_starts_it() {
    let temp = Temp::new("review-send-back-plain", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    failed_check_feedback_box(&temp, &mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert_eq!(
        task.past_blocks.last().and_then(|round| round.resolution),
        Some(crate::domain::Resolution::SentBack)
    );
    assert_eq!(host.prompts, []);
}

/// `ctrl+d` approves: the feedback is stored, the task is done, the round closes as
/// approved, and nothing is sent to the running agent.
#[test]
fn ctrl_d_in_the_feedback_box_approves_without_sending() {
    let temp = Temp::new("review-approve", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    let mut host = fake_host(&temp);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("ship it".into()),
        None,
    )
    .expect("type");
    let approve = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('d'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(approve, BoardIntent::ReplyApprove);
    assert_eq!(model.reply_draft(), None, "the box closed");
    assert_ne!(model.input_mode(), BoardInputMode::EditReply);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Done);
    let closed = task.past_blocks.last().expect("closed round");
    assert_eq!(closed.resolution, Some(crate::domain::Resolution::Approved));
    assert_eq!(
        closed.replies.last().map(|reply| reply.text.as_str()),
        Some("ship it")
    );
    assert_eq!(host.prompts, []);

    // On a blocked task's reply box the chord approves nothing.
    let temp = Temp::new("review-approve-blocked", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["blocked"]);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "x");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplyApprove,
        &mut host,
    );
    assert_eq!(
        model.message(),
        Some("only a task in review can be approved")
    );
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(ids[0])
            .expect("task")
            .status,
        HumanStatus::Blocked
    );
}

/// The feedback box opens inline under a review row too, with done and next above it.
#[test]
fn r_on_a_review_row_opens_the_feedback_box_inline() {
    let temp = Temp::new("review-row", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    let intent = key(&model, KeyCode::Char('r'), KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, intent, None).expect("r");
    assert_eq!(model.row_reply_task(), Some(ids[0]));
    let (screen, _) = board_screen(&model, 100, 24);
    assert!(screen.contains("done   built the card"), "{screen}");
    assert!(screen.contains("feedback to @builder…"), "{screen}");
}

/// `z` hides every row's `└─` message line and marks the rows that had one with `✉`; the
/// palette offers the opposite, and a second `z` brings the lines back. `[board] messages
/// = "hidden"` opens the board hidden.
#[test]
fn z_hides_and_shows_the_message_lines_under_board_rows() {
    let temp = Temp::new("hide-messages", &["builder", "pi"]);
    let (mut domain, mut model, ids) = board(&temp, &["mine", "theirs", "plain"]);
    for (id, on) in [
        (ids[0], crate::domain::BlockOn::You),
        (ids[1], crate::domain::BlockOn::Agent("pi".into())),
    ] {
        domain
            .review(
                id,
                crate::domain::ReviewDraft::from_input(
                    Some("a long message from the builder"),
                    &["a".into()],
                    None,
                    on,
                )
                .expect("draft"),
                "claude",
            )
            .expect("review");
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let row = |screen: &str, title: &str| {
        screen
            .lines()
            .find(|line| line.contains(title))
            .expect("row")
            .trim_end()
            .to_string()
    };
    let palette = |model: &BoardModel| {
        model
            .available_commands()
            .into_iter()
            .find(|command| command.intent == BoardIntent::ToggleMessages)
            .expect("palette command")
            .label
    };
    let (shown, _) = board_screen(&model, 100, 24);
    assert!(shown.contains("└─ @claude: a long message"), "{shown}");
    assert!(!shown.contains('✉'), "{shown}");
    assert_eq!(palette(&model), "hide agent messages");

    let intent = key(&model, KeyCode::Char('z'), KeyModifiers::NONE);
    assert_eq!(intent, BoardIntent::ToggleMessages);
    apply_intent(&mut domain, &mut model, intent.clone(), None).expect("z");
    assert_eq!(model.message(), Some("agent messages hidden"));
    let (hidden, _) = board_screen(&model, 100, 24);
    assert!(!hidden.contains("└─"), "{hidden}");
    assert!(row(&hidden, "T1 mine").ends_with("mine  ✉"), "{hidden}");
    assert!(
        row(&hidden, "T2 theirs").ends_with("@pi reviewing"),
        "{hidden}"
    );
    assert!(!row(&hidden, "T3 plain").contains('✉'), "{hidden}");
    assert_eq!(palette(&model), "show agent messages");

    apply_intent(&mut domain, &mut model, intent, None).expect("z again");
    assert_eq!(model.message(), Some("agent messages shown"));
    // Everything but the status row paints as before the first `z`.
    let rows = |screen: &str| {
        let mut lines: Vec<String> = screen.lines().map(str::to_string).collect();
        lines.remove(lines.len() - 2);
        lines
    };
    assert_eq!(rows(&board_screen(&model, 100, 24).0), rows(&shown));

    model.set_layout_defaults(crate::agents::BoardDefaults {
        messages_hidden: true,
        ..Default::default()
    });
    let (configured, _) = board_screen(&model, 100, 24);
    assert!(!configured.contains("└─"), "{configured}");
    assert!(row(&configured, "T1 mine").ends_with('✉'), "{configured}");
}

/// A review handed to another agent rides IN MOTION with `△` and `@pi reviewing` in its
/// label and no line under it; on you it is `▲` in NEEDS YOU with what was done under the
/// row (`@claude: done`). The right edge is empty.
#[test]
fn a_review_on_another_agent_rides_in_motion() {
    let temp = Temp::new("review-elsewhere", &["builder", "pi"]);
    let (mut domain, mut model, ids) = board(&temp, &["mine", "theirs"]);
    for (id, on) in [
        (ids[0], crate::domain::BlockOn::You),
        (ids[1], crate::domain::BlockOn::Agent("pi".into())),
    ] {
        domain
            .review(
                id,
                crate::domain::ReviewDraft::from_input(
                    Some("done"),
                    &["a".into(), "b".into()],
                    None,
                    on,
                )
                .expect("draft"),
                "claude",
            )
            .expect("review");
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_check(ids[0], 0, crate::domain::CheckState::Passed)
        .expect("pass");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let (screen, _) = board_screen(&model, 100, 24);
    let needs = screen.find("NEEDS YOU").expect("needs you");
    let motion = screen.find("IN MOTION").expect("in motion");
    let lines = screen.lines().collect::<Vec<_>>();
    let row = |title: &str| {
        lines
            .iter()
            .position(|line| line.contains(title))
            .expect("row")
    };
    let (mine_at, theirs_at) = (row("T1 mine"), row("T2 theirs"));
    let (mine, theirs) = (lines[mine_at], lines[theirs_at]);
    assert!(
        mine.contains("▲") && mine.trim_end().ends_with("mine"),
        "{mine}"
    );
    assert!(
        lines[mine_at + 1].starts_with("    └─ @claude: done · "),
        "{screen}"
    );
    assert!(
        theirs.contains("△") && theirs.trim_end().ends_with("theirs  @pi reviewing"),
        "{theirs}"
    );
    assert!(!lines[theirs_at + 1].contains("└─"), "{screen}");
    let at = |line: &str| screen.find(line).expect("row");
    assert!(needs < at(mine) && at(mine) < motion, "{screen}");
    assert!(motion < at(theirs), "{screen}");
}

/// A marked set's `ctrl+r` card puts every task up for review with one draft in one save,
/// and one `ctrl+u` reverses the whole set.
#[test]
fn a_marked_set_review_card_is_one_batch_and_one_undo() {
    let temp = Temp::new("review-batch", &["builder", "pi"]);
    let (mut domain, mut model, ids) = board(&temp, &["one", "two"]);
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    domain
        .set_status(ids[1], HumanStatus::Started)
        .expect("started");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ToggleMarkMode,
        &mut host,
    );
    for id in &ids {
        select(&mut domain, &mut model, *id);
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::MarkToggle,
            &mut host,
        );
    }
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ToggleReview,
        &mut host,
    );
    assert_eq!(model.input_mode(), BoardInputMode::BlockCard);
    let (screen, _) = board_screen(&model, 100, 24);
    assert!(screen.contains("review 2 tasks"), "{screen}");
    for text in ["shared work", "\n", "x"] {
        if text == "\n" {
            handle(
                &temp,
                &mut domain,
                &mut model,
                BoardIntent::BlockCardNextField,
                &mut host,
            );
            continue;
        }
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::EditInsertText(text.into()),
            None,
        )
        .expect("type");
    }
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::BlockCardNewline,
        &mut host,
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("y".into()),
        None,
    )
    .expect("type");
    // on: agent pi.
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::BlockCardNextField,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::BlockCardNextField,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::BlockCardRight,
        &mut host,
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("pi".into()),
        None,
    )
    .expect("type");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::BlockCardConfirm,
        &mut host,
    );
    assert_ne!(
        model.input_mode(),
        BoardInputMode::BlockCard,
        "the card closed"
    );
    assert_eq!(model.marked_count(), 0, "the marks cleared");
    let saved = temp.store.load().expect("reload");
    for id in &ids {
        let task = saved.get(*id).expect("task");
        assert_eq!(task.status, HumanStatus::Review);
        let round = task.block.as_ref().expect("round");
        assert_eq!(round.done.as_deref(), Some("shared work"));
        assert_eq!(
            round
                .checks
                .iter()
                .map(|check| check.text.as_str())
                .collect::<Vec<_>>(),
            ["x", "y"]
        );
        assert_eq!(round.on, crate::domain::BlockOn::Agent("pi".into()));
    }
    assert!(matches!(
        saved.last_undo(),
        Some(crate::domain::UndoEntry::Batch { entries }) if entries.len() == 2
    ));

    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("one").status, HumanStatus::Ready);
    assert_eq!(saved.get(ids[1]).expect("two").status, HumanStatus::Started);
    assert!(ids
        .iter()
        .all(|id| saved.get(*id).expect("task").block.is_none()));
}

/// `ctrl+s` with an empty box on a review never dispatched: the failed check is enough, the
/// round closes as sent back and the dispatched agent is pointed at it.
#[test]
fn an_empty_send_back_with_a_failed_check_dispatches_the_agent() {
    let temp = Temp::new("review-send-back-dispatch", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    failed_check_feedback_box(&temp, &mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(host.ran, 1, "one launch");
    assert_eq!(
        host.prompts,
        [],
        "a fresh launch is pointed at the record instead"
    );
    assert_eq!(model.reply_draft(), None, "the box closed");
    assert_send_back_visible(&temp, &domain, ids[0], None);
}

/// `ctrl+s` on a review whose agent is gone saves the feedback, asks, and the relaunched
/// agent is pointed at the round with that feedback and the failed check.
#[test]
fn a_send_back_to_a_gone_agent_relaunches_it_onto_the_feedback() {
    let temp = Temp::new("review-send-back-gone", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    failed_check_feedback_box(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("fix the flicker".into()),
        None,
    )
    .expect("type");
    let mut host = fake_host(&temp);
    host.agent = Some(false);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert!(model
        .dispatch_prompt()
        .is_some_and(|prompt| prompt.relaunch.is_some()));
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(ids[0])
            .expect("task")
            .status,
        HumanStatus::Review,
        "nothing starts before the relaunch is confirmed"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1);
    assert_eq!(host.prompts, []);
    assert_send_back_visible(&temp, &domain, ids[0], Some("fix the flicker"));
}

/// An empty send-back with no failed check says what is missing and keeps the box, on
/// every route; Shift+Enter keeps its own empty-reply refusal.
#[test]
fn an_empty_send_back_without_a_failed_check_is_refused() {
    let temp = Temp::new("review-send-back-empty", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["plain", "assigned"]);
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let mut host = fake_host(&temp);
    for id in ids.clone() {
        review_page(&temp, &mut domain, &mut model, id, &["tests pass"]);
        apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ReplySaveUnblock,
            &mut host,
        );
        assert_eq!(model.reply_draft(), Some(""), "the box stays");
        let (screen, _) = board_screen(&model, 100, 30);
        assert!(
            screen.contains(crate::ui::board::NOTHING_TO_SEND_BACK),
            "{screen}"
        );
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ReplySave,
            &mut host,
        );
        let (screen, _) = board_screen(&model, 100, 30);
        assert!(screen.contains("type a reply first"), "{screen}");
        assert_eq!(
            temp.store
                .load()
                .expect("reload")
                .get(id)
                .expect("task")
                .status,
            HumanStatus::Review
        );
        apply_intent(&mut domain, &mut model, BoardIntent::CancelEdit, None).expect("esc");
        apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("close");
    }
    assert_eq!(host.ran, 0, "nothing launched");
}

/// `ctrl+d` with an empty box approves only the round the box was opened on: a newer round
/// merged in meanwhile is refused and the box stays.
#[test]
fn approving_an_empty_box_refuses_a_round_replaced_meanwhile() {
    let temp = Temp::new("review-approve-stale", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    elsewhere(&temp, |other| {
        other
            .set_status_by(ids[0], HumanStatus::Started, "builder")
            .expect("started elsewhere");
    });
    elsewhere(&temp, |other| {
        other
            .set_status_by(ids[0], HumanStatus::Review, "builder")
            .expect("round 2 elsewhere");
    });
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplyApprove,
        &mut host,
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Review, "round 2 is not approved");
    assert_eq!(task.block.as_ref().map(|round| round.round), Some(2));
    assert_eq!(model.reply_draft(), Some(""), "the box stays");
    assert_eq!(model.message(), Some(crate::ui::board::BLOCK_REPLACED));
}

/// `ctrl+d` on a dispatched review with its agent running: the feedback is stored, the
/// cleanup card asks, Esc approves nothing, and confirming closes the round as approved.
/// Nothing is ever sent to the agent.
#[test]
fn approving_a_dispatched_review_goes_through_the_cleanup_card() {
    let temp = Temp::new("review-approve-dispatched", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    let worktree = temp.dir.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign builder");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .record_dispatch(
            ids[0],
            crate::domain::Dispatch {
                argv: vec!["true".into()],
                worktree: worktree.to_string_lossy().into_owned(),
                branch: "tsk/earlier".into(),
                base: Some("main".into()),
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: crate::domain::AgentHost::Herdr,
                session: "w0".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record the launch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    let mut host = fake_host(&temp);
    host.cleanup = true;
    agent_running(&domain, &mut host, ids[0]);
    let approve = |domain: &mut DomainState, model: &mut BoardModel, host: &mut FakeHost| {
        apply_intent(domain, model, BoardIntent::BeginReply, None).expect("r");
        apply_intent(
            domain,
            model,
            BoardIntent::EditInsertText("ship it".into()),
            None,
        )
        .expect("type");
        handle(&temp, domain, model, BoardIntent::ReplyApprove, host);
    };
    approve(&mut domain, &mut model, &mut host);
    assert!(
        model.cleanup_prompt().is_some(),
        "the cleanup card asks: {:?}",
        model.message()
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(
        task.status,
        HumanStatus::Review,
        "nothing changes before confirm"
    );
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("ship it"));

    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::CancelCleanup,
        &mut host,
    );
    assert!(model.cleanup_prompt().is_none());
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Review,
        "cancel approves nothing"
    );

    approve(&mut domain, &mut model, &mut host);
    assert!(model.cleanup_prompt().is_some());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::KeepCleanup,
        &mut host,
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Done);
    let round = task.past_blocks.last().expect("closed round");
    assert_eq!(round.resolution, Some(crate::domain::Resolution::Approved));
    assert_eq!(host.prompts, [], "approving never sends");
}

/// A mark made while an approval's worktree check runs drops the check: the landing must
/// not fall through to a plain approve that skips the cleanup card.
#[test]
fn approving_then_marking_a_task_before_the_worktree_check_lands_completes_nothing() {
    let temp = Temp::new("review-approve-marked", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    let worktree = temp.dir.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign builder");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .record_dispatch(
            ids[0],
            crate::domain::Dispatch {
                argv: vec!["true".into()],
                worktree: worktree.to_string_lossy().into_owned(),
                branch: "tsk/earlier".into(),
                base: Some("main".into()),
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: crate::domain::AgentHost::Herdr,
                session: "w0".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record the launch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    let mut host = fake_host(&temp);
    host.cleanup = true;
    host.held_inspections = Some(Vec::new());
    agent_running(&domain, &mut host, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("ship it".into()),
        None,
    )
    .expect("type");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplyApprove,
        &mut host,
    );
    assert!(model.cleanup_prompt().is_none());
    assert_eq!(model.message(), Some("checking T1's worktree…"));
    assert!(model.reply_task_id().is_none(), "the feedback is stored");
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Review);

    // Back on the list by a route other than `Esc` (which cancels the check), with a task
    // marked. Leaving the page already changes the surface the check was taken on, so
    // pin the check to the marked list to reach the landing's own mark guard.
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("list");
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    assert!(model.bulk_verb_active(), "a task is marked");
    host.land_inspections();
    let mut check = model.take_landed_cleanup_check().expect("the check landed");
    check.surface = (model.input_mode(), model.popup());
    model.begin_cleanup_check(check);
    let mut recovery = SaveRecovery::new();
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("loop step");
    assert!(model.cleanup_prompt().is_none());
    assert_eq!(
        model.message(),
        Some("cleanup check dropped · ctrl+d again")
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Review, "nothing is approved");
    assert!(!task.dispatch.as_ref().expect("record").cleaned);
}

/// Approving waits on the worktree check like `ctrl+d`: the feedback is stored at once, and
/// the card opens when the check lands.
#[test]
fn approving_a_dispatched_review_opens_its_card_when_the_worktree_check_lands() {
    let temp = Temp::new("review-approve-held", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    let worktree = temp.dir.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign builder");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .record_dispatch(
            ids[0],
            crate::domain::Dispatch {
                argv: vec!["true".into()],
                worktree: worktree.to_string_lossy().into_owned(),
                branch: "tsk/earlier".into(),
                base: Some("main".into()),
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: crate::domain::AgentHost::Herdr,
                session: "w0".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record the launch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    let mut host = fake_host(&temp);
    host.cleanup = true;
    host.held_inspections = Some(Vec::new());
    agent_running(&domain, &mut host, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("ship it".into()),
        None,
    )
    .expect("type");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplyApprove,
        &mut host,
    );
    assert!(model.cleanup_prompt().is_none());
    assert_eq!(model.message(), Some("checking T1's worktree…"));
    assert!(model.reply_task_id().is_none(), "the feedback is stored");
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Review);

    host.land_inspections();
    let mut recovery = SaveRecovery::new();
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("loop step");
    assert!(model.cleanup_prompt().is_some(), "{:?}", model.message());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::KeepCleanup,
        &mut host,
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Done);
    let round = task.past_blocks.last().expect("closed round");
    assert_eq!(round.resolution, Some(crate::domain::Resolution::Approved));
    assert_eq!(host.prompts, [], "approving never sends");
}

#[test]
fn reply_and_unblock_on_an_unassigned_task_still_goes_to_ready() {
    let temp = Temp::new("reply-unassigned", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["mine"]);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Ready);
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
    assert_eq!(host.ran, 0);
}

#[derive(Default)]
struct ReviewLaunchTestHost {
    held: Option<Vec<(dispatch::ReviewLaunchRequest, dispatch::ReviewLaunchJob)>>,
    result: Option<Result<dispatch::ReviewLaunch, dispatch::ReviewLaunchError>>,
    requests: Vec<dispatch::ReviewLaunchRequest>,
}

impl DispatchHost for ReviewLaunchTestHost {
    fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
        Ok(true)
    }
    fn create_worktree(
        &mut self,
        _: &Path,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        Err("unused".into())
    }
    fn root_pane(&mut self, _: &str) -> Result<String, dispatch::RootPaneError> {
        Err(dispatch::RootPaneError::Failed("unused".into()))
    }
    fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn begin_review_launch(
        &mut self,
        request: dispatch::ReviewLaunchRequest,
    ) -> dispatch::ReviewLaunchJob {
        self.requests.push(request.clone());
        let job = dispatch::ReviewLaunchJob::default();
        if let Some(held) = self.held.as_mut() {
            held.push((request, job.clone()));
        } else {
            let outcome = self.result.clone().unwrap_or_else(|| {
                Ok(dispatch::ReviewLaunch {
                    reviewer: request.reviewer.clone(),
                    label: dispatch::review_label(request.number, &request.reviewer),
                    pane_id: "w9:p2".into(),
                    naming: Some(dispatch::AgentNaming {
                        pane_id: "w9:p2".into(),
                        name: dispatch::review_label(request.number, &request.reviewer),
                    }),
                    reused: false,
                    warning: None,
                })
            });
            job.finish(outcome);
        }
        job
    }
}

fn dispatched_review_page(
    temp: &Temp,
    on: crate::domain::BlockOn,
    cleaned: bool,
) -> (DomainState, BoardModel, uuid::Uuid) {
    let (mut domain, mut model, ids) = board(temp, &["ship feature"]);
    let id = ids[0];
    domain.assign(id, Some("builder".into())).expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .record_dispatch(
            id,
            crate::domain::Dispatch {
                argv: vec!["true".into()],
                worktree: temp.dir.to_string_lossy().into_owned(),
                branch: "tsk/t1-ship-feature".into(),
                base: Some("main".into()),
                base_ref: Some("refs/heads/main".into()),
                base_commit: None,
                base_remote: None,
                host: crate::domain::AgentHost::Herdr,
                session: "w9".into(),
                at: std::time::SystemTime::UNIX_EPOCH,
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("dispatch");
    if cleaned {
        temp.store.reload_merge_save(&mut domain).expect("save");
        domain
            .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
            .expect("clean");
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .review(
            id,
            crate::domain::ReviewDraft::from_input(Some("done"), &["tests".into()], None, on)
                .expect("draft"),
            "builder",
        )
        .expect("review");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, id);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open page");
    (domain, model, id)
}

#[test]
fn ctrl_w_launches_reviewer_through_keyboard_without_mutating_store() {
    let temp = Temp::new("review-launch-inline", &["builder", "pi"]);
    let (mut domain, mut model, _id) =
        dispatched_review_page(&temp, crate::domain::BlockOn::Agent("pi".into()), false);
    let before = std::fs::read(temp.store.path().join("tsk.json")).expect("read before");

    let intent = board_keyboard_intent(
        &model,
        model.input_mode(),
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, Some(BoardIntent::LaunchReviewer));
    assert!(!board_intent_may_persist(
        &model,
        &BoardIntent::LaunchReviewer
    ));

    let mut host = ReviewLaunchTestHost::default();
    let mut named = Vec::new();
    let mut recovery = SaveRecovery::new();
    let quit = handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        intent.expect("intent"),
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("handle");
    assert!(!quit);
    assert_eq!(host.requests.len(), 1);
    assert_eq!(
        model.message(),
        Some("launched @pi to review T1 (review-t1-pi)")
    );
    assert_eq!(
        named,
        vec![dispatch::AgentNaming {
            pane_id: "w9:p2".into(),
            name: "review-t1-pi".into(),
        }]
    );
    let after = std::fs::read(temp.store.path().join("tsk.json")).expect("read after");
    assert_eq!(before, after, "launching a reviewer never mutates tsk.json");
}

#[test]
fn ctrl_w_runs_off_event_loop_blocks_duplicates_and_quit_then_lands() {
    let temp = Temp::new("review-launch-async", &["builder", "pi"]);
    let (mut domain, mut model, _id) =
        dispatched_review_page(&temp, crate::domain::BlockOn::Agent("pi".into()), false);
    let before = std::fs::read(temp.store.path().join("tsk.json")).expect("read before");

    let mut host = ReviewLaunchTestHost {
        held: Some(Vec::new()),
        ..ReviewLaunchTestHost::default()
    };
    let mut recovery = SaveRecovery::new();
    let mut named = Vec::new();

    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::LaunchReviewer,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("first launch");
    assert!(model.review_launch_running());
    assert_eq!(model.message(), Some("launching @pi to review T1…"));
    assert!(named.is_empty());

    // Double press refuses without spawning a second launch.
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::LaunchReviewer,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("second launch");
    assert_eq!(host.requests.len(), 1);
    assert_eq!(
        model.message(),
        Some("a reviewer launch is already running")
    );

    // Quit waits while the reviewer launch is still in flight.
    let quit = handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::Quit,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("quit");
    assert!(!quit);
    assert!(model
        .message()
        .unwrap()
        .contains("reviewer launch is still running"));
    model.begin_quit_after_cleanup();
    assert!(!model.quit_after_cleanup_due());

    // Finish the worker job and drain via board_background_step.
    let (req, job) = host.held.as_mut().unwrap().pop().expect("held job");
    job.finish(Ok(dispatch::ReviewLaunch {
        reviewer: req.reviewer,
        label: "review-t1-pi".into(),
        pane_id: "w9:p2".into(),
        naming: Some(dispatch::AgentNaming {
            pane_id: "w9:p2".into(),
            name: "review-t1-pi".into(),
        }),
        reused: false,
        warning: None,
    }));
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("background step");
    assert!(!model.review_launch_running());
    assert!(model.quit_after_cleanup_due());
    assert_eq!(
        model.message(),
        Some("launched @pi to review T1 (review-t1-pi)")
    );
    assert_eq!(named.len(), 1);
    assert_eq!(
        std::fs::read(temp.store.path().join("tsk.json")).expect("read after"),
        before
    );
}

#[test]
fn review_footer_hint_and_ctrl_w_routing_match_eligibility() {
    let temp = Temp::new("review-footer", &["builder", "pi"]);

    // Review waiting on an agent with an active dispatch shows the hint.
    let (_d, model, _id) =
        dispatched_review_page(&temp, crate::domain::BlockOn::Agent("pi".into()), false);
    let (screen, _) = board_screen(&model, 100, 24);
    assert!(screen.contains("ctrl+w launch @pi"), "{screen}");

    // Cleaned dispatch hides the hint.
    let temp_cleaned = Temp::new("review-footer-cleaned", &["builder", "pi"]);
    let (_d, cleaned_model, _id) = dispatched_review_page(
        &temp_cleaned,
        crate::domain::BlockOn::Agent("pi".into()),
        true,
    );
    let (screen, _) = board_screen(&cleaned_model, 100, 24);
    assert!(!screen.contains("ctrl+w launch"), "{screen}");

    // Review waiting on `you` hides the hint, and ctrl+w surfaces a clear refusal.
    let temp_you = Temp::new("review-footer-you", &["builder", "pi"]);
    let (mut domain, mut you_model, _id) =
        dispatched_review_page(&temp_you, crate::domain::BlockOn::You, false);
    let (screen, _) = board_screen(&you_model, 100, 24);
    assert!(!screen.contains("ctrl+w launch"), "{screen}");
    let intent = board_keyboard_intent(
        &you_model,
        you_model.input_mode(),
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, Some(BoardIntent::LaunchReviewer));
    let mut host = ReviewLaunchTestHost::default();
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp_you.store,
        &mut domain,
        &mut you_model,
        intent.expect("intent"),
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("refuse");
    assert!(host.requests.is_empty());
    assert_eq!(
        you_model.message(),
        Some("T1 is waiting on you, not an agent profile")
    );

    // Blocked page leaves ctrl+w unmapped.
    let temp_blocked = Temp::new("review-blocked-ctrl-w", &["builder", "pi"]);
    let (mut domain, mut blocked_model, ids) = board(&temp_blocked, &["blocked task"]);
    domain
        .block(ids[0], crate::domain::BlockDraft::default(), "builder")
        .expect("block");
    temp_blocked
        .store
        .reload_merge_save(&mut domain)
        .expect("save");
    blocked_model.sync_from_domain(&domain);
    select(&mut domain, &mut blocked_model, ids[0]);
    apply_intent(
        &mut domain,
        &mut blocked_model,
        BoardIntent::OpenTaskPage,
        None,
    )
    .expect("open page");
    assert_eq!(
        board_keyboard_intent(
            &blocked_model,
            blocked_model.input_mode(),
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
        ),
        None
    );

    // Text editors keep ctrl+w as delete-word-left.
    assert_eq!(
        map_key(
            BoardInputMode::EditReply,
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
        ),
        Some(BoardIntent::EditDeleteWordLeft)
    );
}

#[test]
fn review_footer_hides_ctrl_w_and_refuses_when_waiting_on_the_builder() {
    let temp = Temp::new("review-same-as-builder", &["builder"]);
    let (mut domain, mut model, _id) = dispatched_review_page(
        &temp,
        crate::domain::BlockOn::Agent("builder".into()),
        false,
    );
    let (screen, _) = board_screen(&model, 100, 24);
    assert!(!screen.contains("ctrl+w launch"), "{screen}");

    let intent = board_keyboard_intent(
        &model,
        model.input_mode(),
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, Some(BoardIntent::LaunchReviewer));
    let mut host = ReviewLaunchTestHost::default();
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        intent.expect("intent"),
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("refuse");
    assert!(host.requests.is_empty());
    assert_eq!(
        model.message(),
        Some("T1 was built by @builder; set waiting on to another agent profile to review it")
    );
}

#[test]
fn empty_send_back_allows_reviewer_findings_and_skips_builder_or_deleted_replies() {
    let temp = Temp::new("review-send-back-findings", &["builder", "pi"]);
    let (mut domain, mut model, ids) = board(&temp, &["builder-only", "reviewer-left"]);
    for id in ids.iter().copied() {
        domain.assign(id, Some("builder".into())).expect("assign");
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    let mut host = fake_host(&temp);

    // Only builder reply, deleted owner reply, and already-sent owner reply -> still refused.
    review_page(&temp, &mut domain, &mut model, ids[0], &["tests pass"]);
    domain
        .reply(ids[0], "my own builder note", "builder")
        .expect("builder reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .reply(ids[0], "removed note", crate::domain::OWNER)
        .expect("owner reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain.delete_reply(ids[0], 1).expect("delete");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .reply(ids[0], "old note", crate::domain::OWNER)
        .expect("sent owner reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let key = domain
        .get(ids[0])
        .expect("task")
        .block
        .as_ref()
        .expect("block")
        .key();
    assert!(domain
        .mark_reply_sent(ids[0], &key, 2, "old note")
        .expect("mark sent"));
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(model.reply_draft(), Some(""), "the box stays");
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(
        screen.contains(crate::ui::board::NOTHING_TO_SEND_BACK),
        "{screen}"
    );
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(ids[0])
            .expect("task")
            .status,
        HumanStatus::Review
    );

    // Reviewer finding with no owner feedback and no failed check -> sends back.
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("esc");
    review_page(&temp, &mut domain, &mut model, ids[1], &["tests pass"]);
    domain
        .reply(ids[1], "src/lib.rs:10 misses empty case", "pi")
        .expect("reviewer finding");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(ids[1])
            .expect("task")
            .status,
        HumanStatus::Started
    );
}

#[test]
fn ctrl_w_launches_reviewer_in_wide_rail() {
    let temp = Temp::new("review-launch-wide-rail", &["builder", "pi"]);
    let (mut domain, mut model, _id) =
        dispatched_review_page(&temp, crate::domain::BlockOn::Agent("pi".into()), false);
    // From FullTask, one StageLeft enters Rail (board rail + focused task page at 120 cols).
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).expect("rail");
    let (screen, _) = board_screen(&model, 120, 30);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert!(screen.contains("ctrl+w launch @pi"), "{screen}");
    assert!(screen.contains("ship feature"), "{screen}");

    let intent = board_keyboard_intent(
        &model,
        model.input_mode(),
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, Some(BoardIntent::LaunchReviewer));
    let mut host = ReviewLaunchTestHost::default();
    let mut recovery = SaveRecovery::new();
    let mut named = Vec::new();
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        intent.expect("intent"),
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("handle");
    assert_eq!(host.requests.len(), 1);
    assert_eq!(
        model.message(),
        Some("launched @pi to review T1 (review-t1-pi)")
    );
    assert_eq!(named.len(), 1);
    let (screen, _) = board_screen(&model, 120, 30);
    assert!(
        screen.contains("launched @pi to review T1 (review-t1-pi)"),
        "{screen}"
    );
}

#[test]
fn ctrl_w_lands_off_loop_error_without_calling_name_agent() {
    let temp = Temp::new("review-launch-async-err", &["builder", "pi"]);
    let (mut domain, mut model, _id) =
        dispatched_review_page(&temp, crate::domain::BlockOn::Agent("pi".into()), false);
    let mut host = ReviewLaunchTestHost {
        held: Some(Vec::new()),
        ..ReviewLaunchTestHost::default()
    };
    let mut recovery = SaveRecovery::new();
    let mut named = Vec::new();

    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::LaunchReviewer,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("start launch");
    assert!(model.review_launch_running());

    let (_req, job) = host.held.as_mut().unwrap().pop().expect("held job");
    job.finish(Err(dispatch::ReviewLaunchError::AlreadyRunning(
        "review-t1-pi".into(),
    )));
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("background step");
    assert!(!model.review_launch_running());
    assert!(named.is_empty());
    assert_eq!(
        model.message(),
        Some("reviewer review-t1-pi is already running")
    );
}

#[test]
fn ctrl_w_refuses_and_syncs_when_review_round_changed_on_disk() {
    let temp = Temp::new("review-launch-stale-on", &["builder", "pi", "codex"]);
    let (mut domain, mut model, id) =
        dispatched_review_page(&temp, crate::domain::BlockOn::Agent("pi".into()), false);

    // Another client switches waiting-on from @pi to @codex before ctrl+w runs.
    let mut other = temp.store.load().expect("load");
    other
        .set_on(id, crate::domain::BlockOn::Agent("codex".into()))
        .expect("switch waiting on");
    temp.store.reload_merge_save(&mut other).expect("save");

    let mut host = ReviewLaunchTestHost::default();
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::LaunchReviewer,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("handle stale ctrl+w");

    assert!(host.requests.is_empty(), "must not launch @codex blindly");
    assert_eq!(
        model.message(),
        Some("review round changed elsewhere; check the page and press ctrl+w again")
    );
    let (_disp_id, _key, synced_on) = model.page_review_snapshot().expect("synced review round");
    assert_eq!(synced_on, crate::domain::BlockOn::Agent("codex".into()));
}

#[test]
fn review_launch_slot_is_shared_with_focused_project_preview() {
    let temp = Temp::new("review-launch-preview", &["builder", "pi"]);
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "preview review",
            Some("notes".into()),
            TaskScope::Project {
                path: "/repos/preview".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    domain.assign(id, Some("builder".into())).expect("assign");
    domain
        .record_dispatch(
            id,
            crate::domain::Dispatch {
                argv: vec!["true".into()],
                worktree: temp.dir.to_string_lossy().into_owned(),
                branch: "tsk/t1-preview-review".into(),
                base: Some("main".into()),
                base_ref: Some("refs/heads/main".into()),
                base_commit: None,
                base_remote: None,
                host: crate::domain::AgentHost::Herdr,
                session: "w9".into(),
                at: std::time::SystemTime::UNIX_EPOCH,
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("dispatch");
    domain
        .review(
            id,
            crate::domain::ReviewDraft::from_input(
                Some("done"),
                &["tests".into()],
                None,
                crate::domain::BlockOn::Agent("pi".into()),
            )
            .expect("draft"),
            "builder",
        )
        .expect("review");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain = temp.store.load().expect("reload");

    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(crate::ui::queue::NavTab::Projects),
        None,
    )
    .expect("projects overview");
    // Open the project preview rail and open the review task page inside the right seat.
    crate::app::tests::stage_right(&mut domain, &mut model, 2);
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::OpenTaskPage,
        None,
    )
    .expect("open preview task page");
    assert!(model.input_target_mut().page_review_open());

    let mut host = ReviewLaunchTestHost {
        held: Some(Vec::new()),
        ..ReviewLaunchTestHost::default()
    };
    let mut recovery = SaveRecovery::new();
    let mut named = Vec::new();

    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::LaunchReviewer,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("launch from preview");
    assert!(
        model.input_target_mut().review_launch_running(),
        "preview seat sees running launch"
    );
    assert!(
        model.review_launch_running(),
        "outer board sees running launch"
    );
    assert_eq!(host.requests.len(), 1);
    assert_eq!(
        model.input_target_mut().message(),
        Some("launching @pi to review T1…")
    );

    // Pressing ctrl+w again from the preview seat refuses without spawning a duplicate.
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::LaunchReviewer,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("duplicate launch from preview");
    assert_eq!(host.requests.len(), 1);
    assert_eq!(
        model.input_target_mut().message(),
        Some("a reviewer launch is already running")
    );

    // Quitting the outer board waits while the preview-triggered launch runs.
    let quit = handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::Quit,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("quit");
    assert!(!quit);
    assert!(model
        .message()
        .is_some_and(|msg| msg.contains("reviewer launch is still running")));

    let (req, job) = host.held.as_mut().unwrap().pop().expect("held job");
    job.finish(Ok(dispatch::ReviewLaunch {
        reviewer: req.reviewer,
        label: "review-t1-pi".into(),
        pane_id: "w9:p2".into(),
        naming: None,
        reused: false,
        warning: None,
    }));
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
        &mut |naming| named.push(naming),
    )
    .expect("land launch");
    assert!(!model.review_launch_running());
    assert!(!model.input_target_mut().review_launch_running());
    assert_eq!(
        model.input_target_mut().message(),
        Some("launched @pi to review T1 (review-t1-pi)")
    );
}
