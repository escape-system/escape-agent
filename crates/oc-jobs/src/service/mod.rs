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
    collections::{BinaryHeap, HashMap},
    fmt,
    sync::{Arc, Mutex as StdMutex, PoisonError, atomic::AtomicU64},
    time::Duration,
};

use oc_observer::Clock;
use tokio::sync::{Mutex, Notify, Semaphore, watch as tokio_watch};
use tokio_util::sync::CancellationToken;

use crate::{
    config::JobConfig,
    error::JobError,
    types::{Job, JobKind, JobState, LaneStatus, RestartWakeup},
};

use coalesce::CoalesceKey;

pub use tokens::CancellationTokens;
pub use traits::{BoxFuture, JobEvents, JobRunner, JobSource, RestartHook};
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
                events,
                restart_hook: StdMutex::new(None),
                clock,
                tokens: CancellationTokens::default(),
                next_id: AtomicU64::new(next_id),
                scheduler_notify: Arc::new(Notify::new()),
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
    events: Arc<dyn JobEvents>,
    restart_hook: StdMutex<Option<Arc<dyn RestartHook>>>,
    clock: Arc<dyn Clock>,
    tokens: CancellationTokens,
    next_id: AtomicU64,
    scheduler_notify: Arc<Notify>,
    state: Mutex<State>,
}

impl Inner {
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
        let concurrency = self.config.concurrency_for(lane_name);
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

struct JobEntry {
    job: Job,
    sender: tokio_watch::Sender<Job>,
    cancel: CancellationToken,
    sequence: u64,
    coalesce: Option<CoalesceKey>,
}

struct LaneState {
    semaphore: Arc<Semaphore>,
    notify: Arc<Notify>,
    queue: BinaryHeap<Queued>,
    active: usize,
    dispatcher_started: bool,
}

impl LaneState {
    fn new(concurrency: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
            notify: Arc::new(Notify::new()),
            queue: BinaryHeap::new(),
            active: 0,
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
    config: &JobConfig,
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
                concurrency: config.concurrency_for(&name),
                running: lane_state.map_or(0, |l| l.active),
                queued: lane_state.map_or(0, |l| l.queue.len()),
                held,
                scheduled,
                lane: name,
            }
        })
        .collect()
}
