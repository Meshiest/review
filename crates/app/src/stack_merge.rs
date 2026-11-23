//! Merging a stack from the bottom up to the open pull request.
//!
//! A native stack on a forge that merges one in a request (GitHub's
//! asynchronous merge) goes in that one request, all or nothing. Every
//! other stack is merged here, one pull request at a time from the bottom:
//! each is read again, retargeted onto the trunk when its base is still the
//! branch below (GitHub, GitLab and Forgejo usually retarget it themselves
//! when the one below merges), then merged with the chosen method. The
//! first refusal stops it, naming the pull request and the forge's reason;
//! the ones merged before it stay merged.

use std::sync::Arc;

use forge::model::{MergeMethod, MergeOptions, PrState, Sha, StackMerge};
use gpui::{AsyncApp, Context, SharedString, WeakEntity};

use crate::lifecycle::{Action, Notice, and_list};
use crate::model::{PrKey, PrNumber, PullRequest};
use crate::services::Services;
use crate::session::Session;

/// Where one pull request of a stack merge is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepState {
    Waiting,
    /// Its base is moved onto the trunk.
    Retargeting,
    Merging,
    Merged,
    /// In the base branch's merge queue.
    Queued,
    Failed(SharedString),
    /// The merge stopped before its turn, or the forge merged none.
    NotMerged,
}

impl StepState {
    /// The words on its line.
    #[must_use]
    pub fn label(&self) -> SharedString {
        match self {
            Self::Waiting => "Waiting".into(),
            Self::Retargeting => "Retargeting".into(),
            Self::Merging => "Merging".into(),
            Self::Merged => "Merged".into(),
            Self::Queued => "Queued to merge".into(),
            Self::Failed(why) => format!("Failed: {why}").into(),
            Self::NotMerged => "Not merged".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackStep {
    pub number: PrNumber,
    pub title: SharedString,
    pub state: StepState,
}

/// A stack merge, one line per pull request, bottom first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackProgress {
    pub steps: Vec<StackStep>,
}

impl StackProgress {
    fn set(&mut self, at: usize, state: StepState) {
        if let Some(step) = self.steps.get_mut(at) {
            step.state = state;
        }
    }

    /// Every step from `at` on that has not finished.
    fn stop_from(&mut self, at: usize) {
        for step in self.steps.iter_mut().skip(at) {
            if matches!(step.state, StepState::Waiting) {
                step.state = StepState::NotMerged;
            }
        }
    }

    /// Whether a step is still to go.
    #[must_use]
    pub fn running(&self) -> bool {
        self.steps.iter().any(|step| {
            matches!(
                step.state,
                StepState::Waiting | StepState::Retargeting | StepState::Merging
            )
        })
    }
}

/// What a stack merge was asked to do.
#[derive(Clone)]
struct Plan {
    key: PrKey,
    method: MergeMethod,
    delete_branch: bool,
    head: Sha,
    numbers: Vec<PrNumber>,
    base: SharedString,
}

/// How one pull request's turn ended.
enum Turn {
    Merged(Box<forge::model::PullRequest>),
    Failed(String),
}

impl Session {
    /// Runs [`Action::MergeStack`] on `key`, showing each pull request's
    /// progress in the lifecycle. Fixtures (no `services`) merge at once.
    pub(crate) fn run_stack_merge(
        &mut self,
        key: &PrKey,
        action: Action,
        services: Option<Services>,
        cx: &mut Context<Self>,
    ) {
        let Action::MergeStack {
            method,
            delete_branch,
            ref head,
            ref numbers,
            ref base,
            native,
        } = action
        else {
            return;
        };
        let plan = Plan {
            key: key.clone(),
            method,
            delete_branch,
            head: head.clone(),
            numbers: numbers.clone(),
            base: base.clone(),
        };
        let one_request = native
            && self
                .capabilities_for(key)
                .is_some_and(|caps| caps.stack_merge);
        let Some(open) = self.pr_mut(key) else {
            return;
        };
        let steps = plan
            .numbers
            .iter()
            .map(|&number| StackStep {
                number,
                title: open
                    .stack
                    .members
                    .iter()
                    .find(|member| member.key.number == number)
                    .map(|member| member.title.clone())
                    .unwrap_or_default(),
                state: StepState::Waiting,
            })
            .collect();
        open.lifecycle.stack = Some(StackProgress { steps });
        open.lifecycle.notice = None;
        let Some(services) = services else {
            // Fixtures: every pull request merges as asked.
            for (at, &number) in plan.numbers.iter().enumerate() {
                self.stack_progress(key, at, StepState::Merged, cx);
                self.stack_member_merged(&plan, number, None, cx);
            }
            self.stack_merge_done(&plan, None, cx);
            return;
        };
        open.lifecycle.busy = Some(action);
        cx.notify();
        cx.spawn(async move |this, cx| {
            if one_request {
                merge_in_one_request(&this, &services, &plan, cx).await;
            } else {
                merge_bottom_up(&this, &services, &plan, cx).await;
            }
        })
        .detach();
    }

    fn stack_progress(&mut self, key: &PrKey, at: usize, state: StepState, cx: &mut Context<Self>) {
        if let Some(progress) = self
            .pr_mut(key)
            .and_then(|open| open.lifecycle.stack.as_mut())
        {
            progress.set(at, state);
            cx.notify();
        }
    }

    /// Shows `number` merged: its open record and row as the forge answered
    /// (`pr`), or just the state, and its line in the open stack.
    fn stack_member_merged(
        &mut self,
        plan: &Plan,
        number: PrNumber,
        pr: Option<forge::model::PullRequest>,
        cx: &mut Context<Self>,
    ) {
        let member = PrKey::new(plan.key.repo.clone(), number);
        let record = pr.or_else(|| {
            let mut record = self.pr(&member)?.forge_pr()?.clone();
            record.state = PrState::Merged;
            Some(record)
        });
        match record {
            Some(record) if self.pr(&member).is_some() => {
                self.patch_forge_pr(&member, record, cx);
            }
            record => {
                if let Some(row) = self.inbox.get(&member).cloned() {
                    let row = match record {
                        Some(record) if row.source.is_some() => {
                            PullRequest::from_forge(Arc::new(record), row.forge)
                        }
                        _ => PullRequest {
                            state: PrState::Merged,
                            ..row
                        },
                    };
                    self.patch_row(row);
                }
            }
        }
        if let Some(open) = self.pr_mut(&plan.key)
            && let Some(line) = open
                .stack
                .members
                .iter_mut()
                .find(|line| line.key.number == number)
        {
            line.state = PrState::Merged;
        }
        cx.notify();
    }

    /// Ends the merge: the notice, and a fresh read of what may merge.
    /// `failed` names the pull request that stopped it and why.
    fn stack_merge_done(
        &mut self,
        plan: &Plan,
        failed: Option<(PrNumber, String)>,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.pr_mut(&plan.key) else {
            return;
        };
        open.lifecycle.busy = None;
        let sigil = open.pr.forge.sigil();
        let progress = open.lifecycle.stack.as_mut();
        let merged: Vec<String> = progress
            .as_ref()
            .map(|progress| {
                progress
                    .steps
                    .iter()
                    .filter(|step| step.state == StepState::Merged)
                    .map(|step| format!("{sigil}{}", step.number))
                    .collect()
            })
            .unwrap_or_default();
        let queued = progress
            .as_ref()
            .is_some_and(|p| p.steps.iter().any(|s| s.state == StepState::Queued));
        let count = plan.numbers.len();
        let text = match failed {
            Some((number, why)) => {
                let kept = if merged.is_empty() {
                    "nothing was merged".to_owned()
                } else {
                    format!("{} merged", and_list(&merged))
                };
                format!("Stack merge stopped at {sigil}{number}: {why}; {kept}")
            }
            None if queued => format!("The stack of {count} joined the merge queue"),
            None => format!("Merged the stack of {count} into {}", plan.base),
        };
        open.lifecycle.notice = Some(Notice {
            error: text.starts_with("Stack merge stopped"),
            text: text.into(),
        });
        cx.notify();
        self.refresh_lifecycle(&plan.key, cx);
    }
}

/// A native stack in the forge's one request: every line merging, then
/// all merged, all queued, or the reason none merged.
async fn merge_in_one_request(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    cx: &mut AsyncApp,
) {
    let count = plan.numbers.len();
    let update = |state: StepState, cx: &mut AsyncApp| {
        this.update(cx, |session, cx| {
            for at in 0..count {
                session.stack_progress(&plan.key, at, state.clone(), cx);
            }
        })
        .ok();
    };
    update(StepState::Merging, cx);
    let (repo, number) = (plan.key.repo.clone(), plan.key.number);
    let options = MergeOptions::new(plan.method, plan.head.clone());
    let merged = services
        .forge(&plan.key.repo.host, move |forge| async move {
            forge.merge_stack(&repo, number, &options).await
        })
        .await;
    match merged {
        Ok(StackMerge::Merged) => {
            for (at, &number) in plan.numbers.iter().enumerate() {
                let repo = plan.key.repo.clone();
                let read = services
                    .forge(&plan.key.repo.host, move |forge| async move {
                        forge.pull_request(&repo, number).await
                    })
                    .await
                    .ok();
                this.update(cx, |session, cx| {
                    session.stack_progress(&plan.key, at, StepState::Merged, cx);
                    session.stack_member_merged(plan, number, read, cx);
                })
                .ok();
            }
            this.update(cx, |session, cx| session.stack_merge_done(plan, None, cx))
                .ok();
        }
        Ok(StackMerge::Queued) => {
            update(StepState::Queued, cx);
            this.update(cx, |session, cx| session.stack_merge_done(plan, None, cx))
                .ok();
        }
        Err(error) => {
            let why = error.to_string();
            this.update(cx, |session, cx| {
                for at in 0..count {
                    session.stack_progress(&plan.key, at, StepState::NotMerged, cx);
                }
                session.stack_progress(
                    &plan.key,
                    count - 1,
                    StepState::Failed(why.clone().into()),
                    cx,
                );
                session.stack_merge_done(plan, Some((plan.key.number, why)), cx);
            })
            .ok();
        }
    }
}

/// One pull request at a time from the bottom, stopping at the first
/// refusal.
async fn merge_bottom_up(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    cx: &mut AsyncApp,
) {
    for (at, &number) in plan.numbers.iter().enumerate() {
        let state = |state: StepState, cx: &mut AsyncApp| {
            this.update(cx, |session, cx| {
                session.stack_progress(&plan.key, at, state, cx);
            })
            .ok();
        };
        state(StepState::Merging, cx);
        let turn = merge_one(this, services, plan, at, number, cx).await;
        match turn {
            Turn::Merged(pr) => {
                this.update(cx, |session, cx| {
                    session.stack_progress(&plan.key, at, StepState::Merged, cx);
                    session.stack_member_merged(plan, number, Some(*pr), cx);
                })
                .ok();
            }
            Turn::Failed(why) => {
                this.update(cx, |session, cx| {
                    session.stack_progress(
                        &plan.key,
                        at,
                        StepState::Failed(why.clone().into()),
                        cx,
                    );
                    if let Some(progress) = session
                        .pr_mut(&plan.key)
                        .and_then(|open| open.lifecycle.stack.as_mut())
                    {
                        progress.stop_from(at + 1);
                    }
                    session.stack_merge_done(plan, Some((number, why)), cx);
                })
                .ok();
                return;
            }
        }
    }
    this.update(cx, |session, cx| session.stack_merge_done(plan, None, cx))
        .ok();
}

/// `number`'s turn: read it, move its base onto the trunk if it is not
/// there yet, merge it. The open pull request merges at the head its
/// confirmation named; the ones below at the head just read.
async fn merge_one(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    at: usize,
    number: PrNumber,
    cx: &mut AsyncApp,
) -> Turn {
    let call = |op: Op| {
        let repo = plan.key.repo.clone();
        services.forge(&plan.key.repo.host, move |forge| async move {
            match op {
                Op::Read => forge.pull_request(&repo, number).await,
                Op::Retarget(base) => forge.set_base(&repo, number, &base).await,
                Op::Merge(options) => forge.merge(&repo, number, &options).await,
            }
        })
    };
    let pr = match call(Op::Read).await {
        Ok(pr) => pr,
        Err(error) => return Turn::Failed(error.to_string()),
    };
    match pr.state {
        PrState::Merged => return Turn::Merged(Box::new(pr)),
        PrState::Closed => return Turn::Failed("it is closed".to_owned()),
        PrState::Open | PrState::Draft => {}
    }
    if at > 0 && pr.base.name != plan.base.as_ref() {
        this.update(cx, |session, cx| {
            session.stack_progress(&plan.key, at, StepState::Retargeting, cx);
        })
        .ok();
        if let Err(error) = call(Op::Retarget(plan.base.to_string())).await {
            return Turn::Failed(format!("retargeting onto {} failed: {error}", plan.base));
        }
        this.update(cx, |session, cx| {
            session.stack_progress(&plan.key, at, StepState::Merging, cx);
        })
        .ok();
    }
    let head = if number == plan.key.number {
        plan.head.clone()
    } else {
        pr.head.sha.clone()
    };
    let options = MergeOptions {
        delete_branch: plan.delete_branch && pr.head_in_base_repo(),
        ..MergeOptions::new(plan.method, head)
    };
    match call(Op::Merge(options)).await {
        Ok(merged) if merged.state == PrState::Merged => Turn::Merged(Box::new(merged)),
        Ok(_) => Turn::Failed("the forge has not merged it yet".to_owned()),
        Err(error) => Turn::Failed(error.to_string()),
    }
}

/// One forge call of a turn.
enum Op {
    Read,
    Retarget(String),
    Merge(MergeOptions),
}
