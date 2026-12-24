//! Job conveyor service with priority queues, timers, dependencies, merge/split, and restarts.

mod coalesce;
mod control;
mod dispatch;
mod enqueue;
mod jobs;
mod lifecycle;
mod metadata;
mod restart;
mod restore;
mod timer;
mod tokens;
mod traits;
mod watch;

use std::{
    collections::{BinaryHeap, HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex as StdMutex, PoisonError, atomic::AtomicU64},
    time::Duration,
};

use escape_config::WorkspaceBudgets;
use escape_observer::Clock;
use tokio::sync::{Mutex, Notify, watch as tokio_watch};
use tokio_util::sync::CancellationToken;

use crate::{
    budget::{ResourceProbe, SystemResourceProbe},
    config::JobConfig,
    error::JobError,
    types::{Job, JobKind, JobState, LaneStatus, RestartWakeup},
};

use coalesce::CoalesceKey;

pub use tokens::CancellationTokens;
pub use traits::{BoxFuture, DeployRunner, JobEvents, JobRunner, JobSource, RestartHook};
pub use watch::JobWatch;

/// Conveyor-belt job service and scheduler.
#[derive(Clone)]
pub struct JobService {
    inner: Arc<Inner>,
}

impl fmt::Debug for JobService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JobService")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

impl JobService {
    /// Builds a fresh conveyor service without persisted history.
    pub fn new(
        config: JobConfig,
        runner: Arc<dyn JobRunner>,
        events: Arc<dyn JobEvents>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::assemble(config, runner, events, clock, 0)
    }

    /// Attaches a restart hook at construction time.
    #[must_use]
    pub fn with_restart_hook(self, hook: Arc<dyn RestartHook>) -> Self {
        self.set_restart_hook(hook);
        self
    }

    pub(super) fn from_inner(inner: &Arc<Inner>) -> Self {
        Self {
            inner: Arc::clone(inner),
        }
    }

    /// Attaches or replaces the host restart hook after construction / restore.
    pub fn set_restart_hook(&self, hook: Arc<dyn RestartHook>) {
        *self
            .inner
            .restart_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    fn assemble(
        config: JobConfig,
        runner: Arc<dyn JobRunner>,
        events: Arc<dyn JobEvents>,
        clock: Arc<dyn Clock>,
        next_id: u64,
    ) -> Self {
        let mut lanes = HashMap::new();
        for lane in config.lanes.keys() {
            lanes.insert(lane.clone(), LaneState::new(config.concurrency_for(lane)));
        }
        Self {
            inner: Arc::new(Inner {
                config,
                runner,
                deploy_runner: StdMutex::new(None),
                events,
                restart_hook: StdMutex::new(None),
                clock,
                tokens: CancellationTokens::default(),
                next_id: AtomicU64::new(next_id),
                scheduler_notify: Arc::new(Notify::new()),
                budgets: StdMutex::new(WorkspaceBudgets::default()),
                lane_overrides: StdMutex::new(HashMap::new()),
                resource_probe: StdMutex::new(Arc::new(SystemResourceProbe)),
                state: Mutex::new(State {
                    shutdown: false,
                    timer_started: false,
                    sequence: 0,
                    jobs: HashMap::new(),
                    lanes,
                    pending_wakeups: Vec::new(),
                }),
            }),
        }
    }

    /// Immutable lane concurrency configuration.
    pub fn config(&self) -> &JobConfig {
        &self.inner.config
    }

    /// Shared cancellation-token table for command runners.
    pub fn tokens(&self) -> CancellationTokens {
        self.inner.tokens.clone()
    }

    /// Replaces the workspace budget limits used by preflight.
    pub fn set_budgets(&self, budgets: WorkspaceBudgets) {
        *self
            .inner
            .budgets
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = budgets;
    }

    /// Current workspace budget limits.
    pub fn budgets(&self) -> WorkspaceBudgets {
        self.inner
            .budgets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Builder form of [`Self::set_budgets`].
    #[must_use]
    pub fn with_budgets(self, budgets: WorkspaceBudgets) -> Self {
        self.set_budgets(budgets);
        self
    }

    /// Override lane concurrency limits live without restarting the server.
    pub async fn update_lanes(&self, lanes: HashMap<String, usize>) {
        let clamped: HashMap<String, usize> =
            lanes.into_iter().map(|(k, v)| (k, v.max(1))).collect();
        let mut state = self.inner.state.lock().await;
        {
            let mut overrides = self
                .inner
                .lane_overrides
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            overrides.clone_from(&clamped);
        }
        for lane_name in clamped.keys() {
            state
                .lanes
                .entry(lane_name.clone())
                .or_insert_with(|| LaneState::new(self.effective_concurrency(lane_name)));
        }
        let lane_names: Vec<String> = state.lanes.keys().cloned().collect();
        for lane_name in lane_names {
            let target_permits = self.effective_concurrency(&lane_name);
            if let Some(entry) = state.lanes.get_mut(&lane_name)
                && entry.limit != target_permits
            {
                entry.limit = target_permits;
                entry.notify.notify_one();
            }
        }
        self.inner.scheduler_notify.notify_waiters();
    }

    pub(super) fn effective_concurrency(&self, lane: &str) -> usize {
        self.inner.effective_concurrency_inner(lane)
    }

    /// Replaces the resource probe used for disk/RAM samples.
    pub fn set_resource_probe(&self, probe: Arc<dyn ResourceProbe>) {
        *self
            .inner
            .resource_probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = probe;
    }

    /// Builder form of [`Self::set_resource_probe`].
    #[must_use]
    pub fn with_resource_probe(self, probe: Arc<dyn ResourceProbe>) -> Self {
        self.set_resource_probe(probe);
        self
    }

    /// Registers the executor used for `JobKind::Deploy` jobs.
    pub fn set_deploy_runner(&self, runner: Arc<dyn DeployRunner>) {
        *self
            .inner
            .deploy_runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(runner);
    }

    /// Builder form of [`Self::set_deploy_runner`].
    #[must_use]
    pub fn with_deploy_runner(self, runner: Arc<dyn DeployRunner>) -> Self {
        self.set_deploy_runner(runner);
        self
    }

    /// Whether a deploy executor is registered.
    #[must_use]
    pub fn has_deploy_runner(&self) -> bool {
        self.inner
            .deploy_runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Configured manifest `targetDir` (raw string), for audit/deploy.
    #[must_use]
    pub fn target_dir(&self) -> Option<String> {
        self.budgets().target_dir
    }

    /// Active target directories: manifest `targetDir` plus
    /// `CARGO_TARGET_DIR` when set.
    #[must_use]
    pub fn active_target_dirs(&self) -> Vec<String> {
        crate::budget::active_target_dirs(&self.budgets())
    }

    async fn active_heavy_cargo_counts(&self) -> (u64, u64) {
        let state = self.inner.state.lock().await;
        let mut heavy = 0u64;
        let mut cargo = 0u64;
        for entry in state.jobs.values() {
            let job = &entry.job;
            if job.kind != JobKind::Command
                || !matches!(job.state, JobState::Queued | JobState::Running)
            {
                continue;
            }
            if crate::budget::is_cargo_lane(&job.lane) {
                cargo += 1;
                heavy += 1;
            } else if crate::budget::is_heavy_lane(&job.lane) {
                heavy += 1;
            }
        }
        (heavy, cargo)
    }

    /// Checks the configured workspace budgets (disk/RAM plus heavy/cargo
    /// concurrency caps) for a prospective job. Called automatically on enqueue
    /// for deploy and heavy/cargo jobs and exposed for deploy route/runner
    /// preflight.
    pub async fn preflight_budgets(&self, lane: &str, kind: JobKind) -> Result<(), JobError> {
        let budgets = self.budgets();
        self.preflight_budgets_with(&budgets, lane, kind).await
    }

    /// Checks explicit `budgets` (for example the manifest budgets) with the
    /// attached resource probe and active-heap/cargo job counts.
    pub async fn preflight_budgets_with(
        &self,
        budgets: &WorkspaceBudgets,
        lane: &str,
        kind: JobKind,
    ) -> Result<(), JobError> {
        if !crate::budget::budgets_configured(budgets) {
            return Ok(());
        }
        let (active_heavy, active_cargo) = self.active_heavy_cargo_counts().await;
        let probe = self
            .inner
            .resource_probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let path = crate::budget::probe_path(budgets);
        let budgets = budgets.clone();
        let lane = lane.to_owned();
        // Resource probes may spawn a bounded subprocess (`df` on unix,
        // hidden-window PowerShell on Windows), so keep them off async workers.
        tokio::task::spawn_blocking(move || {
            crate::budget::check_budgets(
                &budgets,
                probe.as_ref(),
                &path,
                &lane,
                kind,
                active_heavy,
                active_cargo,
            )
        })
        .await
        .unwrap_or(Err(JobError::Shutdown))
    }
}

pub(super) fn timeout_error(id: &str, timeout: Duration) -> JobError {
    JobError::Timeout {
        id: id.to_owned(),
        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
    }
}

pub(super) struct Inner {
    config: JobConfig,
    runner: Arc<dyn JobRunner>,
    deploy_runner: StdMutex<Option<Arc<dyn DeployRunner>>>,
    events: Arc<dyn JobEvents>,
    restart_hook: StdMutex<Option<Arc<dyn RestartHook>>>,
    clock: Arc<dyn Clock>,
    tokens: CancellationTokens,
    next_id: AtomicU64,
    scheduler_notify: Arc<Notify>,
    budgets: StdMutex<WorkspaceBudgets>,
    lane_overrides: StdMutex<HashMap<String, usize>>,
    resource_probe: StdMutex<Arc<dyn ResourceProbe>>,
    state: Mutex<State>,
}

impl Inner {
    pub(super) fn effective_concurrency_inner(&self, lane: &str) -> usize {
        let overrides = self
            .lane_overrides
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(exact) = overrides.get(lane) {
            return *exact;
        }
        if let Some((prefix, _)) = lane.split_once(':')
            && let Some(val) = overrides.get(prefix)
        {
            return *val;
        }
        if let Some(val) = overrides.get("default") {
            return *val;
        }
        drop(overrides);
        self.config.concurrency_for(lane)
    }

    pub(super) fn deploy_runner(&self) -> Option<Arc<dyn DeployRunner>> {
        self.deploy_runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn restart_hook(&self) -> Option<Arc<dyn RestartHook>> {
        self.restart_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn ensure_timer_started(self: &Arc<Self>, state: &mut State) {
        if state.timer_started {
            self.scheduler_notify.notify_one();
        } else {
            state.timer_started = true;
            tokio::spawn(Arc::clone(self).timer_loop());
        }
    }

    pub(super) fn queue_runnable_job(
        &self,
        state: &mut State,
        id: String,
        lane_name: &str,
        priority: i32,
        sequence: u64,
    ) -> Result<bool, JobError> {
        let concurrency = self.effective_concurrency_inner(lane_name);
        let lane_state = state
            .lanes
            .entry(lane_name.to_owned())
            .or_insert_with(|| LaneState::new(concurrency));
        if self.config.max_queue > 0 && lane_state.queue.len() >= self.config.max_queue {
            return Err(JobError::QueueFull {
                lane: lane_name.to_owned(),
                max: self.config.max_queue,
            });
        }
        lane_state.queue.push(Queued {
            priority,
            sequence,
            id,
        });
        Ok(lane_state.claim_dispatcher())
    }
}

pub(super) struct State {
    shutdown: bool,
    timer_started: bool,
    sequence: u64,
    jobs: HashMap<String, JobEntry>,
    lanes: HashMap<String, LaneState>,
    pending_wakeups: Vec<RestartWakeup>,
}

pub(super) const MAX_MERGE_HOPS: usize = 32;

pub(super) async fn emit_prompt_due(events: &Arc<dyn JobEvents>, job: &Job, run: u32, due_ms: i64) {
    if let Err(err) = events.persist_sync(job).await {
        eprintln!(
            "escape-jobs: failed to persist prompt job `{}` before firing: {err}",
            job.id
        );
        return;
    }
    events.prompt_due(job, run, due_ms);
}

pub(super) fn resolve_merged_target(state: &State, id: &str) -> Result<String, JobError> {
    let mut current = id.to_owned();
    for _ in 0..MAX_MERGE_HOPS {
        let entry = state
            .jobs
            .get(&current)
            .ok_or_else(|| JobError::UnknownJob(current.clone()))?;
        match &entry.job.state {
            JobState::Merged { target_id } if state.jobs.contains_key(target_id) => {
                current.clone_from(target_id);
            }
            _ => return Ok(current),
        }
    }
    Err(JobError::UnknownJob(id.to_owned()))
}

struct JobEntry {
    job: Job,
    sender: tokio_watch::Sender<Job>,
    cancel: CancellationToken,
    sequence: u64,
    coalesce: Option<CoalesceKey>,
    suppressed_sessions: HashSet<String>,
    schedule_anchor_ms: Option<i64>,
}

struct LaneState {
    notify: Arc<Notify>,
    queue: BinaryHeap<Queued>,
    active: usize,
    limit: usize,
    dispatcher_started: bool,
}

impl LaneState {
    fn new(concurrency: usize) -> Self {
        let limit = concurrency.max(1);
        Self {
            notify: Arc::new(Notify::new()),
            queue: BinaryHeap::new(),
            active: 0,
            limit,
            dispatcher_started: false,
        }
    }

    fn claim_dispatcher(&mut self) -> bool {
        if self.dispatcher_started {
            return false;
        }
        self.dispatcher_started = true;
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Queued {
    priority: i32,
    sequence: u64,
    id: String,
}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| other.sequence.cmp(&self.sequence))
            .then_with(|| other.id.cmp(&self.id))
    }
}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub(super) fn lane_status_snapshot(
    concurrency_for: impl Fn(&str) -> usize,
    state: &State,
    lane: Option<&str>,
) -> Vec<LaneStatus> {
    let names: Vec<String> = if let Some(name) = lane {
        vec![name.to_owned()]
    } else {
        let mut names: Vec<String> = state.lanes.keys().cloned().collect();
        names.sort();
        names
    };
    names
        .into_iter()
        .map(|name| {
            let lane_state = state.lanes.get(&name);
            let mut held = 0usize;
            let mut scheduled = 0usize;
            for entry in state.jobs.values() {
                if entry.job.lane == name && entry.job.kind != JobKind::Restart {
                    match entry.job.state {
                        JobState::Held => held += 1,
                        JobState::Scheduled { .. } | JobState::WaitingDep { .. } => {
                            scheduled += 1;
                        }
                        _ => {}
                    }
                }
            }
            LaneStatus {
                concurrency: concurrency_for(&name),
                running: lane_state.map_or(0, |l| l.active),
                queued: lane_state.map_or(0, |l| l.queue.len()),
                held,
                scheduled,
                lane: name,
            }
        })
        .collect()
}
