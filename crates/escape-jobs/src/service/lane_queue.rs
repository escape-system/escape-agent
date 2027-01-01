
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
