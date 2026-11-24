//! Merging a stack from the bottom up to the open pull request.
//!
//! Every pull request merges at the head it was confirmed at, or not at
//! all. A native stack on a forge that merges one in a request (GitHub's
//! asynchronous merge) goes in that one request, all or nothing, once the
//! forge's stack read again is still the one confirmed, its pull requests
//! read while it runs so each shows merged as it lands. Every other stack
//! is merged here, one pull request at a time from the bottom: each is
//! read again and must still be open, at its confirmed head and on the
//! branch below (or already the trunk); it is retargeted onto the trunk
//! when its base is still the branch below (GitHub, GitLab and Forgejo
//! usually retarget it themselves when the one below merges), then merged
//! with the chosen method once the forge has checked whether it can merge
//! (GitLab checks again after each retarget and each merge below; the
//! pipeline is not waited for), and watched until the forge says it
//! merged. The first refusal stops it, naming the pull request and the
//! reason; the ones merged before it stay merged.

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use forge::model::{
    ForgeKind, MergeMethod, MergeOptions, Mergeability, PrState, Stack, StackMerge, StackSource,
};
use futures::future::{self, Either};
use gpui::{AsyncApp, Context, SharedString, WeakEntity};

use crate::ci;
use crate::lifecycle::{Action, Notice, StackPin, and_list, blocker_label};
use crate::model::{PrKey, PrNumber, PullRequest};
use crate::services::Services;
use crate::session::Session;

/// Where one pull request of a stack merge is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepState {
    Waiting,
    /// Its base is moved onto the trunk.
    Retargeting,
    /// The forge is checking whether it can merge.
    Checking,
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
            Self::Checking => "Waiting for the forge to check it".into(),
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
                StepState::Waiting
                    | StepState::Retargeting
                    | StepState::Checking
                    | StepState::Merging
            )
        })
    }
}

/// What a stack merge was asked to do.
#[derive(Clone)]
struct Plan {
    key: PrKey,
    forge: ForgeKind,
    method: MergeMethod,
    delete_branch: bool,
    /// Bottom first, ending with the open pull request.
    members: Vec<StackPin>,
    base: SharedString,
}

impl Plan {
    fn numbers(&self) -> Vec<PrNumber> {
        self.members.iter().map(|pin| pin.number).collect()
    }

    /// `number` as the forge names it, `#7` or `!7`.
    fn name(&self, number: PrNumber) -> String {
        format!("{}{number}", self.forge.sigil())
    }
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
            ref members,
            ref base,
            native,
        } = action
        else {
            return;
        };
        if members.is_empty() {
            return;
        }
        let one_request = native
            && self
                .capabilities_for(key)
                .is_some_and(|caps| caps.stack_merge);
        let Some(open) = self.pr_mut(key) else {
            return;
        };
        let plan = Plan {
            key: key.clone(),
            forge: open.pr.forge,
            method,
            delete_branch,
            members: members.clone(),
            base: base.clone(),
        };
        let steps = plan
            .numbers()
            .into_iter()
            .map(|number| StackStep {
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
            for (at, number) in plan.numbers().into_iter().enumerate() {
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
        let count = plan.members.len();
        let text = match failed {
            Some((number, why)) => {
                let kept = if merged.is_empty() {
                    "nothing was merged".to_owned()
                } else {
                    format!("{} merged", and_list(&merged))
                };
                let why = why.trim_end_matches('.');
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

/// Between reads of the pull requests of a stack merging in one request:
/// as often as the forge looks at the merge itself.
const LANDING_POLL: Duration = Duration::from_secs(2);

/// How long a pull request of a bottom-up merge waits for the forge to
/// check it, and then to merge it, before the stack stops.
const SETTLE_WAIT: Duration = Duration::from_secs(180);

/// A native stack in the forge's one request: every line merging, each
/// turning merged as the forge lands it, then the rest merged, queued, or
/// the reason they did not merge. The forge's stack is read again first and
/// must still be the one confirmed; afterwards each pull request not seen
/// merged yet is read and shows merged only if the forge says so.
async fn merge_in_one_request(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    cx: &mut AsyncApp,
) {
    let count = plan.members.len();
    // The lines the forge was seen to merge while the request ran.
    let mut landed = vec![false; count];
    let update = |state: StepState, landed: &[bool], cx: &mut AsyncApp| {
        this.update(cx, |session, cx| {
            for at in (0..count).filter(|&at| !landed[at]) {
                session.stack_progress(&plan.key, at, state.clone(), cx);
            }
        })
        .ok();
    };
    let refuse = |why: String, landed: &[bool], cx: &mut AsyncApp| {
        update(StepState::NotMerged, landed, cx);
        this.update(cx, |session, cx| {
            session.stack_progress(
                &plan.key,
                count - 1,
                StepState::Failed(why.clone().into()),
                cx,
            );
            session.stack_merge_done(plan, Some((plan.key.number, why)), cx);
        })
        .ok();
    };
    update(StepState::Merging, &landed, cx);
    let (repo, number) = (plan.key.repo.clone(), plan.key.number);
    let stack = services
        .forge(&plan.key.repo.host, move |forge| async move {
            forge.stack(&repo, number).await
        })
        .await;
    let changed = match stack {
        Ok(stack) => stack_changed(plan, &stack),
        Err(error) => Some(format!("its stack was not read again: {}", error.reason())),
    };
    if let Some(why) = changed {
        refuse(why, &landed, cx);
        return;
    }
    let (repo, head) = (plan.key.repo.clone(), plan.members[count - 1].head.clone());
    let options = MergeOptions::new(plan.method, head);
    let merged = services.forge(&plan.key.repo.host, move |forge| async move {
        forge.merge_stack(&repo, number, &options).await
    });
    let merged = while_landing(this, services, plan, merged, &mut landed, cx).await;
    match merged {
        Ok(StackMerge::Merged) => {
            let mut failed = None;
            for (at, number) in plan.numbers().into_iter().enumerate() {
                if landed[at] {
                    continue;
                }
                let read = read_member(services, plan, number).await;
                let read = match read {
                    Ok(pr) if pr.state == PrState::Merged => Ok(pr),
                    Ok(_) => Err("the forge has not merged it".to_owned()),
                    Err(error) => Err(format!(
                        "it was not read after the merge: {}",
                        error.reason()
                    )),
                };
                this.update(cx, |session, cx| match &read {
                    Ok(pr) => {
                        session.stack_progress(&plan.key, at, StepState::Merged, cx);
                        session.stack_member_merged(plan, number, Some(pr.clone()), cx);
                    }
                    Err(why) => {
                        let state = StepState::Failed(why.clone().into());
                        session.stack_progress(&plan.key, at, state, cx);
                    }
                })
                .ok();
                if let Err(why) = read {
                    failed.get_or_insert((number, why));
                }
            }
            this.update(cx, |session, cx| session.stack_merge_done(plan, failed, cx))
                .ok();
        }
        Ok(StackMerge::Queued) => {
            update(StepState::Queued, &landed, cx);
            this.update(cx, |session, cx| session.stack_merge_done(plan, None, cx))
                .ok();
        }
        Err(error) => refuse(error.reason(), &landed, cx),
    }
}

/// Waits for the one `request`, meanwhile reading each pull request not
/// seen merged yet every [`LANDING_POLL`], so its line turns merged (and
/// its row and record with it) as soon as the forge lands it. After a
/// failed read the next waits longer, doubling up to [`ci::RETRY_MAX`].
async fn while_landing<T>(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    request: impl Future<Output = T>,
    landed: &mut [bool],
    cx: &mut AsyncApp,
) -> T {
    let mut request = pin!(request);
    let mut retry = ci::RETRY_MIN;
    let mut tick = cx.background_executor().timer(LANDING_POLL);
    loop {
        tick = match future::select(request.as_mut(), tick).await {
            Either::Left((answer, _)) => return answer,
            // Timed from this look, not from when its reads end.
            Either::Right(((), _)) => cx.background_executor().timer(LANDING_POLL),
        };
        let mut read_all = true;
        for (at, number) in plan.numbers().into_iter().enumerate() {
            if landed[at] {
                continue;
            }
            let pr = match read_member(services, plan, number).await {
                Ok(pr) if pr.state == PrState::Merged => pr,
                Ok(_) => continue,
                Err(_) => {
                    read_all = false;
                    continue;
                }
            };
            landed[at] = true;
            let shown = this.update(cx, |session, cx| {
                session.stack_progress(&plan.key, at, StepState::Merged, cx);
                session.stack_member_merged(plan, number, Some(pr), cx);
            });
            if shown.is_err() {
                // The session is gone: nothing is left to show it on.
                return request.await;
            }
        }
        if read_all {
            retry = ci::RETRY_MIN;
        } else {
            tick = cx.background_executor().timer(retry);
            retry = (retry * 2).min(ci::RETRY_MAX);
        }
    }
}

/// The forge's read of pull request `number` of the stack.
async fn read_member(
    services: &Services,
    plan: &Plan,
    number: PrNumber,
) -> forge::Result<forge::model::PullRequest> {
    let repo = plan.key.repo.clone();
    services
        .forge(&plan.key.repo.host, move |forge| async move {
            forge.pull_request(&repo, number).await
        })
        .await
}

/// Why the forge's `stack` is no longer the one `plan` confirmed: its own
/// stack, with the same pull requests up to the open one in order, on the
/// same trunk, each open (or merged already) at its confirmed head and not
/// known to conflict with its base. `None` when it still is.
fn stack_changed(plan: &Plan, stack: &Stack) -> Option<String> {
    if stack.source != StackSource::Native {
        return Some("the forge no longer has it in a stack".to_owned());
    }
    let upto = stack.position_of(plan.key.number).map_or(0, |at| at + 1);
    let links = &stack.links[..upto];
    let numbers: Vec<PrNumber> = links.iter().map(|link| link.number).collect();
    if numbers != plan.numbers() {
        let names: Vec<String> = numbers.iter().map(|&n| plan.name(n)).collect();
        return Some(if names.is_empty() {
            "it is no longer in its stack".to_owned()
        } else {
            format!("its stack is now {}", and_list(&names))
        });
    }
    if let Some(bottom) = links.first()
        && bottom.base != plan.base.as_ref()
    {
        let name = plan.name(bottom.number);
        return Some(format!("the base of {name} changed to {}", bottom.base));
    }
    for (link, pin) in links.iter().zip(&plan.members) {
        let name = plan.name(link.number);
        match link.state {
            PrState::Open | PrState::Merged => {}
            PrState::Draft => return Some(format!("{name} is a draft")),
            PrState::Closed => return Some(format!("{name} is closed")),
        }
        match &link.head_sha {
            Some(sha) if *sha == pin.head => {}
            Some(sha) => {
                return Some(format!(
                    "the head of {name} moved to {} since you confirmed",
                    sha.short()
                ));
            }
            None => return Some(format!("the forge did not say the head of {name}")),
        }
        if link.conflicts == Some(true) && link.state != PrState::Merged {
            return Some(format!("{name} has a merge conflict with {}", link.base));
        }
    }
    None
}

/// One pull request at a time from the bottom, stopping at the first
/// refusal.
async fn merge_bottom_up(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    cx: &mut AsyncApp,
) {
    for (at, number) in plan.numbers().into_iter().enumerate() {
        let state = |state: StepState, cx: &mut AsyncApp| {
            this.update(cx, |session, cx| {
                session.stack_progress(&plan.key, at, state, cx);
            })
            .ok();
        };
        state(StepState::Merging, cx);
        let turn = merge_one(this, services, plan, at, cx).await;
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

/// The turn of the pull request at `at`: read it; it must still be open,
/// at the head confirmed, on the branch below it (or already on the trunk;
/// the bottom one on the trunk) and not in conflict with it; move its base
/// onto the trunk if it is not there yet; merge it at that head.
async fn merge_one(
    this: &WeakEntity<Session>,
    services: &Services,
    plan: &Plan,
    at: usize,
    cx: &mut AsyncApp,
) -> Turn {
    let pin = &plan.members[at];
    let number = pin.number;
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
        Err(error) => return Turn::Failed(error.reason()),
    };
    match pr.state {
        PrState::Merged => return Turn::Merged(Box::new(pr)),
        PrState::Closed => return Turn::Failed("it is closed".to_owned()),
        PrState::Draft => return Turn::Failed("it is a draft".to_owned()),
        PrState::Open => {}
    }
    if pr.head.sha != pin.head {
        return Turn::Failed(format!(
            "its head moved to {} since you confirmed",
            pr.head.sha.short()
        ));
    }
    let base = pr.base.name.as_str();
    let retarget = base != plan.base.as_ref();
    if retarget {
        let below = at.checked_sub(1).map(|below| &plan.members[below].branch);
        if below.is_none_or(|branch| branch.as_ref() != base) {
            return Turn::Failed(format!("its base changed to {base}"));
        }
    }
    if pr.conflicts == Some(true) {
        return Turn::Failed(format!("it has a merge conflict with {base}"));
    }
    let state = |state: StepState, cx: &mut AsyncApp| {
        this.update(cx, |session, cx| {
            session.stack_progress(&plan.key, at, state, cx);
        })
        .ok();
    };
    if retarget {
        state(StepState::Retargeting, cx);
        if let Err(error) = call(Op::Retarget(plan.base.to_string())).await {
            return Turn::Failed(format!(
                "retargeting onto {} failed: {}",
                plan.base,
                error.reason()
            ));
        }
    }
    // A merge below or a retarget has the forge check this one again.
    let verdict = if at > 0 || retarget {
        state(StepState::Checking, cx);
        match checked(services, plan, number, cx).await {
            Ok(verdict) => verdict,
            Err(why) => return Turn::Failed(why),
        }
    } else {
        None
    };
    state(StepState::Merging, cx);
    let options = MergeOptions {
        delete_branch: plan.delete_branch && pr.head_in_base_repo(),
        ..MergeOptions::new(plan.method, pin.head.clone())
    };
    match call(Op::Merge(options)).await {
        Ok(merged) if merged.state == PrState::Merged => Turn::Merged(Box::new(merged)),
        Ok(_) => landed(services, plan, number, cx).await,
        // The forge's own blockers say more than its refusal does.
        Err(error) => Turn::Failed(
            verdict
                .filter(|verdict| verdict.mergeable == Some(false) && !verdict.reasons.is_empty())
                .map_or_else(
                    || error.reason(),
                    |verdict| {
                        let reasons: Vec<String> = verdict
                            .reasons
                            .iter()
                            .map(|&reason| blocker_label(reason).to_owned())
                            .collect();
                        and_list(&reasons)
                    },
                ),
        ),
    }
}

/// The forge's verdict on whether `number` can merge, once it has checked:
/// read every [`LANDING_POLL`] while it is computing, up to [`SETTLE_WAIT`].
/// `None` when the forge cannot say; the merge then tries anyway.
async fn checked(
    services: &Services,
    plan: &Plan,
    number: PrNumber,
    cx: &mut AsyncApp,
) -> Result<Option<Mergeability>, String> {
    let mut waited = Duration::ZERO;
    loop {
        let repo = plan.key.repo.clone();
        let read = services
            .forge(&plan.key.repo.host, move |forge| async move {
                forge.mergeability(&repo, number).await
            })
            .await;
        let Ok(verdict) = read else {
            return Ok(None);
        };
        if verdict.mergeable.is_some() {
            return Ok(Some(verdict));
        }
        if waited >= SETTLE_WAIT {
            return Err(format!(
                "the forge was still checking it after {} minutes",
                SETTLE_WAIT.as_secs() / 60
            ));
        }
        cx.background_executor().timer(LANDING_POLL).await;
        waited += LANDING_POLL;
    }
}

/// A merge the forge took but had not finished when it answered: read
/// every [`LANDING_POLL`] until it reads merged, up to [`SETTLE_WAIT`].
async fn landed(services: &Services, plan: &Plan, number: PrNumber, cx: &mut AsyncApp) -> Turn {
    let mut waited = Duration::ZERO;
    while waited < SETTLE_WAIT {
        cx.background_executor().timer(LANDING_POLL).await;
        waited += LANDING_POLL;
        match read_member(services, plan, number).await {
            Ok(pr) if pr.state == PrState::Merged => return Turn::Merged(Box::new(pr)),
            Ok(pr) if pr.state == PrState::Closed => {
                return Turn::Failed("it was closed".to_owned());
            }
            Ok(_) | Err(_) => {}
        }
    }
    Turn::Failed("the forge has not merged it yet".to_owned())
}

/// One forge call of a turn.
enum Op {
    Read,
    Retarget(String),
    Merge(MergeOptions),
}

#[cfg(test)]
mod tests {
    use forge::model::{Sha, StackLink};

    use super::*;
    use crate::model::RepoRef;

    fn pin(number: u64) -> StackPin {
        StackPin {
            number: PrNumber(number),
            head: Sha::new(format!("{number}").repeat(20)),
            branch: format!("b{number}").into(),
        }
    }

    fn link(number: u64) -> StackLink {
        StackLink {
            number: PrNumber(number),
            title: String::new(),
            state: PrState::Open,
            head: format!("b{number}"),
            base: if number == 1 {
                "main".to_owned()
            } else {
                format!("b{}", number - 1)
            },
            head_sha: Some(pin(number).head),
            conflicts: None,
        }
    }

    fn stack(links: Vec<StackLink>) -> Stack {
        Stack {
            source: StackSource::Native,
            number: Some(774),
            links,
        }
    }

    #[test]
    fn a_native_stack_merges_in_one_request_only_as_it_was_confirmed() {
        let plan = Plan {
            key: PrKey::new(RepoRef::new("github.com", "acme", "api"), PrNumber(2)),
            forge: ForgeKind::GitHub,
            method: MergeMethod::Squash,
            delete_branch: false,
            members: vec![pin(1), pin(2)],
            base: "main".into(),
        };
        let why = |edit: fn(&mut Stack)| {
            let mut read = stack(vec![link(1), link(2), link(3)]);
            edit(&mut read);
            stack_changed(&plan, &read)
        };
        assert_eq!(why(|_| {}), None, "the one above it does not count");
        assert_eq!(
            why(|s| s.source = StackSource::BaseBranch).as_deref(),
            Some("the forge no longer has it in a stack")
        );
        assert_eq!(
            why(|s| {
                s.links.remove(0);
            })
            .as_deref(),
            Some("its stack is now #2")
        );
        assert_eq!(
            why(|s| s.links.retain(|l| l.number != PrNumber(2))).as_deref(),
            Some("it is no longer in its stack")
        );
        assert_eq!(
            why(|s| s.links[0].base = "release".to_owned()).as_deref(),
            Some("the base of #1 changed to release")
        );
        assert_eq!(
            why(|s| s.links[0].state = PrState::Draft).as_deref(),
            Some("#1 is a draft")
        );
        assert_eq!(
            why(|s| s.links[1].state = PrState::Closed).as_deref(),
            Some("#2 is closed")
        );
        assert_eq!(why(|s| s.links[0].state = PrState::Merged), None);
        assert_eq!(
            why(|s| s.links[0].head_sha = Some(Sha::new("f00dfee0"))).as_deref(),
            Some("the head of #1 moved to f00dfee since you confirmed")
        );
        assert_eq!(
            why(|s| s.links[1].head_sha = None).as_deref(),
            Some("the forge did not say the head of #2")
        );
        assert_eq!(
            why(|s| s.links[0].conflicts = Some(true)).as_deref(),
            Some("#1 has a merge conflict with main")
        );
        assert_eq!(
            why(|s| s.links[1].conflicts = Some(true)).as_deref(),
            Some("#2 has a merge conflict with b1")
        );
        assert_eq!(
            why(|s| {
                s.links[0].state = PrState::Merged;
                s.links[0].conflicts = Some(true);
            }),
            None,
            "a merged one no longer conflicts"
        );
        assert_eq!(
            why(|s| s.links[2].conflicts = Some(true)),
            None,
            "nor does the one above it count"
        );
    }
}
