//! A stacked pull request's Conversation: the stack chip in the header and
//! the stack it opens, and merging the stack from the merge box, on
//! fixtures and on a fake forge (bottom up with retargets, each next one
//! waiting for the forge to check it and to land the merge, a refusal
//! midway, a native stack in one request with each line merged as the
//! forge lands it, each pull request held to the head, state and base it
//! was confirmed at, a conflict below the open one holding the stack back,
//! and the forge's reason for a refusal), also from the merge menus.

use std::sync::Arc;
use std::time::Duration;

use app::fixtures::Fixtures;
use app::lifecycle::Load;
use app::model::PrKey;
use app::panels::PanelKind;
use app::session::OpenMode;
use app::stack_merge::StepState;
use forge::model::{ForgeKind, PrNumber, PrState, Sha};
use gpui::{SharedString, TestAppContext};

use crate::harness::{
    FakeForge, Options, Scratch, ShellWindow, fake_services, flat, go_live, open_shell,
};

/// The fixture stack, bottom first: #38 on main, then #39, #40 and #41.
const STACK: [u64; 4] = [38, 39, 40, 41];

fn shown(shell: &mut ShellWindow, number: u64, kind: PanelKind) -> bool {
    shell
        .panel_of(number, kind)
        .is_some_and(|id| shell.is_shown(id))
}

fn state(shell: &mut ShellWindow, key: &PrKey) -> PrState {
    let session = shell.session();
    let key = key.clone();
    shell.update(move |_, cx| session.read(cx).pr(&key).expect("open").pr.state)
}

/// Scrolls the conversation until the element with `selector` is inside it.
fn reveal(shell: &mut ShellWindow, selector: &'static str) {
    for _ in 0..80 {
        let body = shell.bounds_of("conversation-body");
        let element = shell.bounds_of(selector);
        if element.top() >= body.top() && element.bottom() <= body.bottom() {
            return;
        }
        let dy = if element.top() < body.top() {
            -200.0
        } else {
            200.0
        };
        shell.scroll_at(body.center(), dy);
    }
    panic!("{selector} never came into view");
}

#[gpui::test]
fn the_stack_chip_lists_the_stack_and_opens_an_entry(cx: &mut TestAppContext) {
    let mut shell = open_shell(
        cx,
        Options {
            theme: flat(),
            ..Options::default()
        },
    );
    shell.show(40, PanelKind::Conversation, OpenMode::Permanent);
    assert!(shell.drawn("stack-chip"), "#40 is third of four");
    assert!(!shell.drawn("stack-popover"));

    shell.click("stack-chip");
    assert!(shell.drawn("stack-popover"));
    let tops: Vec<f32> = STACK
        .iter()
        .rev()
        .map(|n| {
            f32::from(
                shell
                    .bounds_of(String::leak(format!("stack-entry-{n}")))
                    .top(),
            )
        })
        .collect();
    assert!(
        tops.windows(2).all(|pair| pair[0] < pair[1]),
        "top first: {tops:?}"
    );
    let base = shell.bounds_of("stack-base");
    assert!(
        f32::from(base.top()) > tops[tops.len() - 1],
        "the trunk last"
    );

    shell.click("stack-chip");
    assert!(!shell.drawn("stack-popover"), "a second click closes it");
    shell.click("stack-chip");
    shell.click("stack-entry-39");
    assert!(!shell.drawn("stack-popover"), "a pick closes it");
    assert!(
        shown(&mut shell, 39, PanelKind::Conversation),
        "#39 opens as from its inbox row"
    );
    assert!(shell.drawn("stack-chip"), "#39 has the chip too");
}

#[gpui::test]
fn a_pull_request_not_in_a_stack_has_no_chip(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.show(42, PanelKind::Conversation, OpenMode::Permanent);
    assert!(shell.drawn("pr-meta"));
    assert!(!shell.drawn("stack-chip"));
}

/// The fixture stack on a [`FakeForge`], #40's Conversation shown once the
/// forge's merge settings and its stack are in.
fn live_stack(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    native: bool,
) -> (ShellWindow, Arc<FakeForge>, PrKey) {
    live_stack_with(cx, scratch, native, |_| {})
}

/// [`live_stack`] on a fake that `setup` changes before the app reads it.
fn live_stack_with(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    native: bool,
    setup: impl FnOnce(&FakeForge),
) -> (ShellWindow, Arc<FakeForge>, PrKey) {
    let fixtures = Fixtures::load();
    let records: Vec<forge::model::PullRequest> = STACK
        .iter()
        .map(|&n| {
            let key = fixtures
                .inbox
                .prs
                .iter()
                .find(|pr| pr.key.number == PrNumber(n))
                .map(|pr| pr.key.clone())
                .expect("a stack fixture");
            let mut pr = fixtures.forge_pr(&key).expect("its forge record");
            pr.state = PrState::Open;
            pr
        })
        .collect();
    let key = PrKey::new(records[2].repo.clone(), records[2].number);
    let fake = FakeForge::with_pull_request(
        ForgeKind::Forgejo,
        &key.repo.host,
        Vec::new(),
        Some(records[2].clone()),
    );
    for (ix, pr) in records.iter().enumerate() {
        if ix != 2 {
            fake.add_pull_request(pr.clone());
        }
    }
    if native {
        fake.use_native_stacks();
    }
    setup(&fake);
    let services = fake_services(
        scratch,
        vec![fake.clone() as Arc<dyn forge::Forge>],
        std::slice::from_ref(&key.repo),
    );
    // What the live app probes at sign-in.
    services.set_capabilities(&key.repo.host, forge::Forge::capabilities(fake.as_ref()));
    let mut shell = open_shell(
        cx,
        Options {
            theme: flat(),
            ..Options::default()
        },
    );
    go_live(&mut shell, services, records, ForgeKind::Forgejo);
    let session = shell.session();
    shell.update(|_, cx| {
        session.update(cx, |session, cx| {
            session.show(&key, PanelKind::Conversation, OpenMode::Permanent, cx);
        });
    });
    let ready = key.clone();
    shell.settle_until("the merge settings and the stack", |cx| {
        session.read(cx).pr(&ready).is_some_and(|open| {
            matches!(open.lifecycle.mergeability, Load::Ready(_))
                && open.lifecycle.settings.ready().is_some()
                && open.stack.members.len() == STACK.len()
                && open.stack.native == native
        })
    });
    (shell, fake, key)
}

/// Clicks the stack's merge and confirms it, then waits for it to end.
fn merge_stack(shell: &mut ShellWindow, key: &PrKey) {
    merge_stack_after(shell, key, || {});
}

/// [`merge_stack`] with `change` made on the forge while the confirmation
/// is up: after the stack and its heads are fixed, so no refresh of the
/// stack can take it back before the merge reads it.
fn merge_stack_after(shell: &mut ShellWindow, key: &PrKey, change: impl FnOnce()) {
    reveal(shell, "merge-box-stack");
    shell.click_element(SharedString::from("merge-box-merge-stack"));
    assert!(shell.drawn("merge-box-confirm-card"), "it asks first");
    change();
    shell.click_element(SharedString::from("merge-box-confirm"));
    let session = shell.session();
    let key = key.clone();
    shell.settle_until("the stack merge to end", |cx| {
        session.read(cx).pr(&key).is_some_and(|open| {
            open.lifecycle.busy.is_none()
                && open
                    .lifecycle
                    .stack
                    .as_ref()
                    .is_some_and(|progress| !progress.running())
        })
    });
}

fn steps(shell: &mut ShellWindow, key: &PrKey) -> Vec<(u64, StepState)> {
    let session = shell.session();
    let key = key.clone();
    shell.update(move |_, cx| {
        session
            .read(cx)
            .pr(&key)
            .and_then(|open| open.lifecycle.stack.clone())
            .map(|progress| {
                progress
                    .steps
                    .into_iter()
                    .map(|step| (step.number.0, step.state))
                    .collect()
            })
            .unwrap_or_default()
    })
}

fn notice(shell: &mut ShellWindow, key: &PrKey) -> String {
    let session = shell.session();
    let key = key.clone();
    shell.update(move |_, cx| {
        session
            .read(cx)
            .pr(&key)
            .and_then(|open| open.lifecycle.notice.as_ref())
            .map(|notice| notice.text.to_string())
            .unwrap_or_default()
    })
}

#[gpui::test]
fn the_stack_merges_from_the_bottom_up_retargeting_each_next_one(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-merge");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    reveal(&mut shell, "merge-box-stack");
    let session = shell.session();
    let label = shell.update(|_, cx| {
        let open = session.read(cx).open_pr().expect("open");
        open.lifecycle.chosen_method()
    });
    assert_eq!(label, Some(forge::model::MergeMethod::Squash));
    assert!(
        shell
            .element(SharedString::from("merge-box-merge"))
            .is_some(),
        "the plain merge stays"
    );
    merge_stack(&mut shell, &key);

    let head = |n: u64| {
        Fixtures::load()
            .inbox
            .prs
            .iter()
            .find(|pr| pr.key.number == PrNumber(n))
            .map(|pr| pr.sha.to_string())
            .expect("a stack fixture")
    };
    assert_eq!(
        fake.retries(),
        [
            format!("merge 38 Squash delete=false at {}", head(38)),
            "base 39 main".to_owned(),
            format!("merge 39 Squash delete=false at {}", head(39)),
            "base 40 main".to_owned(),
            format!("merge 40 Squash delete=false at {}", head(40)),
        ],
        "bottom first, each retargeted onto main before it merges"
    );
    assert_eq!(state(&mut shell, &key), PrState::Merged);
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::Merged),
            (39, StepState::Merged),
            (40, StepState::Merged),
        ]
    );
    assert_eq!(notice(&mut shell, &key), "Merged the stack of 3 into main");
    assert!(shell.drawn("merge-box-stack-progress"));
    let rows = shell.update(|_, cx| {
        let inbox = session.read(cx).inbox.clone();
        STACK.map(|n| {
            inbox
                .prs
                .iter()
                .find(|pr| pr.key.number == PrNumber(n))
                .map(|pr| pr.state)
        })
    });
    assert_eq!(
        rows,
        [
            Some(PrState::Merged),
            Some(PrState::Merged),
            Some(PrState::Merged),
            Some(PrState::Open),
        ],
        "the inbox rows show it; #41 above stays open"
    );
}

/// The log with each run of the same entry kept once.
fn runs(log: Vec<String>) -> Vec<String> {
    let mut log = log;
    log.dedup();
    log
}

#[gpui::test]
fn each_next_one_waits_for_the_forge_to_check_it_and_to_merge_it(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-settle");
    let (mut shell, fake, key) = live_stack_with(cx, &scratch, false, |fake| {
        fake.recheck_after_merge(3);
        fake.merge_in_background(2);
    });
    reveal(&mut shell, "merge-box-stack");
    shell.click_element(SharedString::from("merge-box-merge-stack"));
    shell.click_element(SharedString::from("merge-box-confirm"));
    // The polls wait on the clock: move it on until the merge ends, noting
    // each pull request seen waiting for the forge's check.
    let mut checking = Vec::new();
    for _ in 0..200 {
        for (n, state) in steps(&mut shell, &key) {
            if state == StepState::Checking && !checking.contains(&n) {
                checking.push(n);
            }
        }
        let progress = steps(&mut shell, &key);
        if !progress.is_empty()
            && progress
                .iter()
                .all(|(_, state)| matches!(state, StepState::Merged | StepState::Failed(_)))
        {
            break;
        }
        shell.advance(Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(checking, [39, 40], "the line says so while it waits");

    let head = |n: u64| {
        Fixtures::load()
            .inbox
            .prs
            .iter()
            .find(|pr| pr.key.number == PrNumber(n))
            .map(|pr| pr.sha.to_string())
            .expect("a stack fixture")
    };
    let log = runs(fake.retries());
    let at = |entry: &str| {
        log.iter()
            .position(|e| e == entry)
            .unwrap_or_else(|| panic!("{entry} in {log:?}"))
    };
    for (below, n) in [(38, 39), (39, 40)] {
        let merge = at(&format!("merge {n} Squash delete=false at {}", head(n)));
        assert!(
            at(&format!("landed {below}")) < at(&format!("base {n} main")),
            "{n} is retargeted once {below} landed: {log:?}"
        );
        assert!(
            at(&format!("base {n} main")) < at(&format!("check {n}"))
                && at(&format!("check {n}")) < merge,
            "and merged once the forge checked it: {log:?}"
        );
    }
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::Merged),
            (39, StepState::Merged),
            (40, StepState::Merged),
        ]
    );
    assert_eq!(notice(&mut shell, &key), "Merged the stack of 3 into main");
}

#[gpui::test]
fn a_refused_merge_midway_stops_the_stack_and_names_it(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-refused");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    fake.refuse_merge(39, "Required status check \"ci\" is failing");
    merge_stack(&mut shell, &key);

    let sent = fake.retries();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[0].starts_with("merge 38 "), "{sent:?}");
    assert_eq!(sent[1], "base 39 main");
    assert!(sent[2].starts_with("merge 39 "), "{sent:?}");
    assert!(
        !sent.iter().any(|line| line.contains(" 40 ")),
        "nothing is sent for #40 after the refusal: {sent:?}"
    );
    let why = "Required status check \"ci\" is failing";
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::Merged),
            (39, StepState::Failed(why.into())),
            (40, StepState::NotMerged),
        ],
        "the forge's reason, not the request it answered"
    );
    assert_eq!(
        notice(&mut shell, &key),
        format!("Stack merge stopped at #39: {why}; #38 merged")
    );
    assert_eq!(state(&mut shell, &key), PrState::Open);
    reveal(&mut shell, "merge-box-notice");
    assert!(shell.drawn("stack-step-39"));
}

#[gpui::test]
fn a_native_stack_merges_in_one_request(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-native");
    let (mut shell, fake, key) = live_stack(cx, &scratch, true);
    reveal(&mut shell, "merge-box-stack");
    assert!(
        !shell.drawn("merge-box-stack-why"),
        "every head is known, so nothing holds it back"
    );
    merge_stack(&mut shell, &key);

    let sent = fake.retries();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("merge-stack 40 Squash at "), "{sent:?}");
    assert_eq!(state(&mut shell, &key), PrState::Merged);
    assert!(
        steps(&mut shell, &key)
            .iter()
            .all(|(_, state)| *state == StepState::Merged)
    );

    shell.click("stack-chip");
    assert!(shell.drawn("stack-popover"));
    let title = shell.update(|_, cx| {
        let session = app::session::Session::global(cx);
        session
            .read(cx)
            .open_pr()
            .and_then(|open| open.stack.number)
    });
    assert_eq!(title, Some(774), "the popover names the forge's stack");
}

/// The inbox row's state of each of [`STACK`].
fn rows(shell: &mut ShellWindow) -> [Option<PrState>; 4] {
    let session = shell.session();
    shell.update(move |_, cx| {
        let inbox = session.read(cx).inbox.clone();
        STACK.map(|n| {
            inbox
                .prs
                .iter()
                .find(|pr| pr.key.number == PrNumber(n))
                .map(|pr| pr.state)
        })
    })
}

#[gpui::test]
fn a_native_stack_shows_each_pull_request_merged_as_it_lands(cx: &mut TestAppContext) {
    use StepState::{Merged, Merging};
    let scratch = Scratch::new("stack-native-landing");
    let (mut shell, fake, key) =
        live_stack_with(cx, &scratch, true, |fake| fake.hold_stack_merges());
    reveal(&mut shell, "merge-box-stack");
    shell.click_element(SharedString::from("merge-box-merge-stack"));
    shell.click_element(SharedString::from("merge-box-confirm"));
    let held = fake.clone();
    shell.settle_until("the stack merge to be sent", |_| held.stack_merge_held());
    assert_eq!(
        steps(&mut shell, &key),
        [(38, Merging), (39, Merging), (40, Merging)]
    );

    // The forge lands them bottom up while its one request runs; the app
    // looks every two seconds, as the forge looks at the merge.
    let poll = Duration::from_secs(2);
    assert_eq!(fake.land_next(), 38);
    shell.advance(poll);
    let session = shell.session();
    let watched = key.clone();
    let landed = |at: usize| {
        let (session, key) = (session.clone(), watched.clone());
        move |cx: &mut gpui::App| {
            session.read(cx).pr(&key).is_some_and(|open| {
                open.lifecycle
                    .stack
                    .as_ref()
                    .is_some_and(|progress| progress.steps[at].state == Merged)
            })
        }
    };
    shell.settle_until("#38 to show merged", landed(0));
    assert_eq!(
        steps(&mut shell, &key),
        [(38, Merged), (39, Merging), (40, Merging)],
        "the bottom one merged while the others still merge"
    );
    assert_eq!(
        rows(&mut shell),
        [
            Some(PrState::Merged),
            Some(PrState::Open),
            Some(PrState::Open),
            Some(PrState::Open),
        ],
        "its inbox row too"
    );

    assert_eq!(fake.land_next(), 39);
    shell.advance(poll);
    shell.settle_until("#39 to show merged", landed(1));
    assert_eq!(
        steps(&mut shell, &key),
        [(38, Merged), (39, Merged), (40, Merging)]
    );

    assert_eq!(fake.land_next(), 40, "the last one answers the merge");
    let ended = key.clone();
    shell.settle_until("the stack merge to end", |cx| {
        session.read(cx).pr(&ended).is_some_and(|open| {
            open.lifecycle.busy.is_none()
                && open
                    .lifecycle
                    .stack
                    .as_ref()
                    .is_some_and(|progress| !progress.running())
        })
    });
    assert_eq!(
        steps(&mut shell, &key),
        [(38, Merged), (39, Merged), (40, Merged)]
    );
    assert_eq!(notice(&mut shell, &key), "Merged the stack of 3 into main");
    assert_eq!(state(&mut shell, &key), PrState::Merged);
    let sent = fake.retries();
    assert_eq!(sent.len(), 1, "still one request: {sent:?}");
}

#[gpui::test]
fn the_merge_menus_list_the_stack_merges(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-menus");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    shell.click("merge-split-menu");
    assert!(shell.drawn("merge-method-squash"));
    assert!(
        shell.drawn("merge-stack-method-squash"),
        "below the methods"
    );
    assert!(shell.drawn("merge-stack-method-merge"));
    shell.click("merge-stack-method-merge");
    assert!(
        shell.drawn("action-confirm-card"),
        "it asks as the stack button does"
    );
    shell.click_element(SharedString::from("action-cancel"));
    assert!(fake.retries().is_empty(), "{:?}", fake.retries());

    reveal(&mut shell, "merge-box-method");
    shell.click("merge-box-method");
    assert!(shell.drawn("merge-box-methods"));
    assert!(shell.drawn("merge-box-stack-merge-squash"));
    assert!(
        !shell.drawn("merge-box-stack-merge-why"),
        "nothing holds it back"
    );
    shell.click("merge-box-stack-merge-merge");
    assert!(shell.drawn("merge-box-confirm-card"), "it asks first");
    assert!(fake.retries().is_empty(), "{:?}", fake.retries());
    shell.click_element(SharedString::from("merge-box-confirm"));
    let session = shell.session();
    let ended = key.clone();
    shell.settle_until("the stack merge to end", |cx| {
        session.read(cx).pr(&ended).is_some_and(|open| {
            open.lifecycle.busy.is_none()
                && open
                    .lifecycle
                    .stack
                    .as_ref()
                    .is_some_and(|progress| !progress.running())
        })
    });
    let sent = fake.retries();
    assert_eq!(sent.len(), 5, "{sent:?}");
    assert!(
        sent[0].starts_with("merge 38 Merge "),
        "the method picked, not the one chosen: {sent:?}"
    );
    assert_eq!(notice(&mut shell, &key), "Merged the stack of 3 into main");
}

#[gpui::test]
fn a_pull_request_with_none_below_it_lists_no_stack_merges(cx: &mut TestAppContext) {
    let mut shell = open_shell(
        cx,
        Options {
            theme: flat(),
            ..Options::default()
        },
    );
    // #42 is in no stack; #38 is the bottom of one.
    for number in [42, 38] {
        shell.show(number, PanelKind::Conversation, OpenMode::Permanent);
        shell.click("merge-split-menu");
        assert!(shell.drawn("merge-method-squash"), "#{number}");
        assert!(!shell.drawn("merge-stack-method-squash"), "#{number}");
        shell.click("merge-split-menu");
    }
    shell.show(40, PanelKind::Conversation, OpenMode::Permanent);
    shell.click("merge-split-menu");
    assert!(
        shell.drawn("merge-stack-method-squash"),
        "#40 has two below"
    );
}

/// A head none of the fixtures has, as after a push.
fn pushed() -> Sha {
    Sha::new("f00dfee0".repeat(5))
}

/// The stack merge stopped at `number` because `why`, after sending only
/// what starts with `sent`: the ones below it merged, the ones above not.
fn assert_stopped(
    shell: &mut ShellWindow,
    fake: &FakeForge,
    key: &PrKey,
    sent: &[&str],
    number: u64,
    why: &str,
) {
    let lines = fake.retries();
    assert_eq!(lines.len(), sent.len(), "{lines:?}");
    for (line, start) in lines.iter().zip(sent) {
        assert!(line.starts_with(start), "{lines:?}");
    }
    let steps = steps(shell, key);
    let at = steps
        .iter()
        .position(|(n, _)| *n == number)
        .expect("its step");
    assert!(
        steps[..at]
            .iter()
            .all(|(_, state)| *state == StepState::Merged),
        "{steps:?}"
    );
    assert_eq!(steps[at], (number, StepState::Failed(why.into())));
    assert!(
        steps[at + 1..]
            .iter()
            .all(|(_, state)| *state == StepState::NotMerged),
        "{steps:?}"
    );
    let notice = notice(shell, key);
    assert!(
        notice.starts_with(&format!("Stack merge stopped at #{number}: {why}; ")),
        "{notice}"
    );
    assert_eq!(state(shell, key), PrState::Open);
}

#[gpui::test]
fn a_head_pushed_below_since_the_confirmation_stops_the_stack(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-head-moved");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    fake.after_merge(38, 39, |pr| pr.head.sha = pushed());
    merge_stack(&mut shell, &key);
    assert_stopped(
        &mut shell,
        &fake,
        &key,
        &["merge 38 "],
        39,
        "its head moved to f00dfee since you confirmed",
    );
}

#[gpui::test]
fn a_draft_in_the_stack_stops_it(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-draft");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    fake.after_merge(38, 39, |pr| pr.state = PrState::Draft);
    merge_stack(&mut shell, &key);
    assert_stopped(&mut shell, &fake, &key, &["merge 38 "], 39, "it is a draft");
}

#[gpui::test]
fn a_bottom_on_another_base_stops_the_stack_before_anything_merges(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-bottom-base");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    merge_stack_after(&mut shell, &key, || {
        fake.edit_pull_request(38, |pr| "release".clone_into(&mut pr.base.name));
    });
    assert_stopped(
        &mut shell,
        &fake,
        &key,
        &[],
        38,
        "its base changed to release",
    );
    assert!(
        notice(&mut shell, &key).ends_with("; nothing was merged"),
        "{}",
        notice(&mut shell, &key)
    );
}

#[gpui::test]
fn a_pull_request_pointed_elsewhere_stops_the_stack(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-repointed");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    fake.after_merge(38, 39, |pr| "elsewhere".clone_into(&mut pr.base.name));
    merge_stack(&mut shell, &key);
    assert_stopped(
        &mut shell,
        &fake,
        &key,
        &["merge 38 "],
        39,
        "its base changed to elsewhere",
    );
}

#[gpui::test]
fn a_native_stack_that_changed_since_the_confirmation_is_not_sent(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-native-changed");
    let (mut shell, fake, key) = live_stack(cx, &scratch, true);
    merge_stack_after(&mut shell, &key, || {
        fake.edit_pull_request(39, |pr| pr.head.sha = pushed());
    });

    assert!(fake.retries().is_empty(), "{:?}", fake.retries());
    let why = "the head of #39 moved to f00dfee since you confirmed";
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::NotMerged),
            (39, StepState::NotMerged),
            (40, StepState::Failed(why.into())),
        ]
    );
    assert_eq!(
        notice(&mut shell, &key),
        format!("Stack merge stopped at #40: {why}; nothing was merged")
    );
    assert_eq!(state(&mut shell, &key), PrState::Open);
}

#[gpui::test]
fn a_stack_with_a_head_not_known_cannot_merge(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-head-unknown");
    let (mut shell, fake, _key) =
        live_stack_with(cx, &scratch, true, |fake| fake.hide_stack_heads());
    reveal(&mut shell, "merge-box-stack");
    assert!(shell.drawn("merge-box-stack-why"), "it says why");
    shell.click_element(SharedString::from("merge-box-merge-stack"));
    assert!(
        !shell.drawn("merge-box-confirm-card"),
        "it does not ask to merge without the heads"
    );
    shell.click("merge-split-menu");
    assert!(
        shell.drawn("merge-stack-method-squash"),
        "the menu lists it, held back"
    );
    shell.click("merge-stack-method-squash");
    assert!(!shell.drawn("action-confirm-card"));
    assert!(fake.retries().is_empty(), "{:?}", fake.retries());
}

#[gpui::test]
fn a_native_stack_shows_merged_only_what_the_forge_merged(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-native-partial");
    let (mut shell, fake, key) = live_stack(cx, &scratch, true);
    fake.refuse_merge(39, "lost");
    merge_stack(&mut shell, &key);

    let why = "the forge has not merged it";
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::Merged),
            (39, StepState::Failed(why.into())),
            (40, StepState::Merged),
        ]
    );
    assert_eq!(
        notice(&mut shell, &key),
        format!("Stack merge stopped at #39: {why}; #38 and #40 merged")
    );
}

/// The stack of `native` or derived pull requests with #38 at the bottom in
/// conflict with main: the stack button says so and does nothing, and the
/// stack lists #38 as conflicting.
fn a_conflict_at_the_bottom_holds_the_stack_back(cx: &mut TestAppContext, native: bool) {
    let scratch = Scratch::new(if native {
        "stack-conflict-native"
    } else {
        "stack-conflict"
    });
    let (mut shell, fake, key) = live_stack_with(cx, &scratch, native, |fake| fake.conflict(38));
    let why = shell.update(|_, cx| app::pr_header::stack_merge_blocked(&key, cx));
    assert_eq!(why.as_deref(), Some("#38 has a merge conflict with main"));
    reveal(&mut shell, "merge-box-stack");
    assert!(shell.drawn("merge-box-stack-why"), "it says why");
    shell.click_element(SharedString::from("merge-box-merge-stack"));
    assert!(
        !shell.drawn("merge-box-confirm-card"),
        "it does not ask to merge a stack that conflicts"
    );
    assert!(fake.retries().is_empty(), "{:?}", fake.retries());

    reveal(&mut shell, "merge-box-method");
    shell.click("merge-box-method");
    assert!(
        shell.drawn("merge-box-stack-merge-why"),
        "the list's stack merges say why too"
    );
    shell.click("merge-box-stack-merge-squash");
    assert!(!shell.drawn("merge-box-confirm-card"));
    shell.click("merge-split-menu");
    shell.click("merge-stack-method-squash");
    assert!(!shell.drawn("action-confirm-card"));
    shell.click("merge-split-menu");
    assert!(fake.retries().is_empty(), "{:?}", fake.retries());

    shell.click("stack-chip");
    assert!(shell.drawn("stack-entry-38-conflict"), "the stack marks it");
    assert!(!shell.drawn("stack-entry-39-conflict"));
}

#[gpui::test]
fn a_conflict_at_the_bottom_holds_a_derived_stack_back(cx: &mut TestAppContext) {
    a_conflict_at_the_bottom_holds_the_stack_back(cx, false);
}

#[gpui::test]
fn a_conflict_at_the_bottom_holds_a_native_stack_back(cx: &mut TestAppContext) {
    a_conflict_at_the_bottom_holds_the_stack_back(cx, true);
}

#[gpui::test]
fn a_conflict_since_the_confirmation_stops_the_stack_before_it_merges(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-conflict-later");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    merge_stack_after(&mut shell, &key, || fake.conflict(39));
    assert_stopped(
        &mut shell,
        &fake,
        &key,
        &["merge 38 "],
        39,
        "it has a merge conflict with cora/pack-reader",
    );
}

#[gpui::test]
fn a_native_stack_with_a_conflict_since_the_confirmation_is_not_sent(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-native-conflict");
    let (mut shell, fake, key) = live_stack(cx, &scratch, true);
    merge_stack_after(&mut shell, &key, || fake.conflict(38));

    assert!(fake.retries().is_empty(), "{:?}", fake.retries());
    let why = "#38 has a merge conflict with main";
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::NotMerged),
            (39, StepState::NotMerged),
            (40, StepState::Failed(why.into())),
        ]
    );
    assert_eq!(
        notice(&mut shell, &key),
        format!("Stack merge stopped at #40: {why}; nothing was merged")
    );
    assert_eq!(state(&mut shell, &key), PrState::Open);
}

#[gpui::test]
fn a_refused_native_stack_says_the_forge_reason(cx: &mut TestAppContext) {
    let scratch = Scratch::new("stack-native-refused");
    let (mut shell, fake, key) = live_stack(cx, &scratch, true);
    fake.refuse_stack_merge("Pull request cannot be merged because it has a merge conflict.");
    merge_stack(&mut shell, &key);

    let sent = fake.retries();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("merge-stack 40 "), "{sent:?}");
    let why = "Pull request cannot be merged because it has a merge conflict";
    assert_eq!(
        steps(&mut shell, &key),
        [
            (38, StepState::NotMerged),
            (39, StepState::NotMerged),
            (40, StepState::Failed(why.into())),
        ],
        "the forge's reason, not the request it answered"
    );
    assert_eq!(
        notice(&mut shell, &key),
        format!("Stack merge stopped at #40: {why}; nothing was merged")
    );
}

#[gpui::test]
fn a_refused_merge_says_the_forge_reason(cx: &mut TestAppContext) {
    let scratch = Scratch::new("merge-refused");
    let (mut shell, fake, key) = live_stack(cx, &scratch, false);
    fake.refuse_merge(
        40,
        "Head branch was modified. Review and try the merge again.",
    );
    reveal(&mut shell, "merge-box");
    shell.click_element(SharedString::from("merge-box-merge"));
    reveal(&mut shell, "merge-box-confirm-card");
    shell.click_element(SharedString::from("merge-box-confirm"));
    let session = shell.session();
    let done = key.clone();
    shell.settle_until("the merge to end", |cx| {
        session
            .read(cx)
            .pr(&done)
            .is_some_and(|open| open.lifecycle.busy.is_none() && open.lifecycle.notice.is_some())
    });
    assert_eq!(
        notice(&mut shell, &key),
        "Merge failed: Head branch was modified. Review and try the merge again"
    );
}
