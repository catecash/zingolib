//! Per-session counters and elapsed times for work between published scan results.
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::task::JoinHandle;

tokio::task_local! { static CURRENT: Diagnostics; }
tokio::task_local! { static BATCH: (u64, u32); }

/// One worker load. Block ranges are inclusive. No addresses or transaction IDs.
#[derive(Default, Clone)]
pub struct Batch {
    /// Scanner task number.
    pub task: u64,
    /// First block.
    pub first: u32,
    /// Last block.
    pub last: u32,
    /// Worker start in Unix milliseconds.
    pub started: u64,
    /// Most recent phase.
    pub phase: &'static str,
    /// Phase transition in Unix milliseconds.
    pub changed: u64,
    /// Targets before local scanning.
    pub known: u64,
    /// Full transaction requests scheduled.
    pub targets: u64,
    /// Transactions that passed the ID check and wallet scan in this batch.
    pub checked: u64,
    /// Successful responses.
    pub fetched: u64,
    /// Resolved directly from discovery.
    pub reused: u64,
    /// Failed responses.
    pub errors: u64,
    /// Most recent successful response in Unix milliseconds.
    pub progress: Option<u64>,
    /// Worker finish in Unix milliseconds.
    pub finished: Option<u64>,
    /// Publication in Unix milliseconds.
    pub applied: Option<u64>,
}

pub(crate) fn phase(key: (u64, u32), name: &'static str) {
    update(|d| {
        if let Some(b) = d
            .batches
            .iter_mut()
            .rev()
            .find(|b| (b.task, b.first) == key)
        {
            if b.phase == name {
                return;
            }
            b.phase = name;
            b.changed = now_ms();
            match name {
                "Finished" | "Failed" => b.finished = Some(b.changed),
                "Published" => b.applied = Some(b.changed),
                _ => {}
            }
            let (first, last) = (b.first, b.last);
            d.record(name, first, last, None, 0, 0);
        }
    });
}

pub(crate) fn batch_update(f: impl FnOnce(&mut Batch)) {
    let _ = BATCH.try_with(|key| {
        update(|d| {
            if let Some(b) = d
                .batches
                .iter_mut()
                .rev()
                .find(|b| (b.task, b.first) == *key)
            {
                f(b);
            }
        })
    });
}

pub(crate) async fn batch_scope<F: Future>(
    key: (u64, u32),
    last: u32,
    known: u64,
    future: F,
) -> F::Output {
    update(|d| {
        if d.batches.len() >= 12 {
            let index = d
                .batches
                .iter()
                .position(|b| b.applied.is_some() || b.phase == "Failed")
                .unwrap_or(0);
            d.batches.remove(index);
        }
        let now = now_ms();
        d.batches.push(Batch {
            task: key.0,
            first: key.1,
            last,
            known,
            started: now,
            changed: now,
            phase: "Worker started",
            ..Default::default()
        });
    });
    range("Worker started", key.1, last);
    BATCH.scope(key, future).await
}

/// Shared by the engine and its loader and workers for one sync session.
#[derive(Clone, Default)]
pub struct Diagnostics(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    counters: Counters,
    next: u64,
    recent: std::collections::VecDeque<Call>,
    active: Vec<(u64, Stage, Instant, u64)>,
}

/// One interval captured at the sync method boundary, without arguments or results.
#[derive(Clone)]
pub struct Call {
    /// Unique within this session.
    pub id: u64,
    /// Fixed method or wait name.
    pub method: &'static str,
    /// Unix milliseconds at entry.
    pub start: u64,
    /// Unix milliseconds at exit, absent for running operations.
    pub end: Option<u64>,
    /// Duration measured using a monotonic clock.
    pub us: u64,
}

/// One event in the current wallet's in-memory scan history.
#[derive(Clone)]
pub struct Activity {
    /// Monotonic sequence within this session.
    pub sequence: u64,
    /// Unix milliseconds of the most recent event in the range.
    pub time: u64,
    /// Stage identifier for the display layer.
    pub stage: &'static str,
    /// First block, inclusive.
    pub first: u32,
    /// Last block, inclusive.
    pub last: u32,
    /// Requested transaction ID for transaction events.
    pub tx: Option<String>,
    /// One-based transaction number in this batch, zero for block events.
    pub position: u64,
    /// Number of transaction targets in this batch.
    pub total: u64,
}

impl Counters {
    fn record(&mut self, stage: &'static str, first: u32, last: u32, tx: Option<String>, position: u64, total: u64) {
        self.sequence += 1;
        if self.activity.len() >= 192 {
            self.activity.pop_front();
        }
        self.activity.push_back(Activity {
            sequence: self.sequence, time: now_ms(), stage, first, last, tx, position, total,
        });
    }

    pub(crate) fn block(&mut self, height: u32) {
        self.blocks += 1;
        self.last_block = Some(height);
        if let Some(previous) = self.activity.back_mut()
            && previous.stage == "blocks"
            && previous.last.checked_add(1) == Some(height)
        {
            previous.last = height;
            previous.time = now_ms();
            return;
        }
        self.record("blocks", height, height, None, 0, 0);
    }
}

pub(crate) fn transaction(stage: &'static str, height: u32, id: impl std::fmt::Display, position: u64, total: u64) {
    update(|d| {
        if stage == "checked" {
            d.checked += 1;
        }
        d.record(stage, height, height, Some(id.to_string()), position, total);
    });
}

pub(crate) fn range(stage: &'static str, first: u32, last: u32) {
    update(|d| d.record(stage, first, last, None, 0, 0));
}

/// Cumulative work and age of the oldest active operation in each stage.
#[derive(Default, Clone)]
pub struct Counters {
    /// Recent events in chronological order.
    pub activity: std::collections::VecDeque<Activity>,
    /// Most recent compact block received across all ranges.
    pub last_block: Option<u32>,
    /// Transactions that passed the ID check and wallet scan in this session.
    pub checked: u64,
    sequence: u64,
    /// Running calls followed by recent completed calls, newest first.
    pub calls: Vec<Call>,
    /// Session start in Unix milliseconds.
    pub started: u64,
    /// Most recent twelve scan loads.
    pub batches: Vec<Batch>,
    /// Compact blocks received across all streams, including refetches.
    pub blocks: u64,
    /// Block stream retries.
    pub retries: u64,
    /// Successful transaction fetches.
    pub transactions: u64,
    /// Resolved directly from discovery.
    pub reused: u64,
    /// Failed transaction fetches.
    pub request_errors: u64,
    /// Snapshot refusals retried before returning.
    pub snapshot_retries: u64,
    /// Successful worker batches.
    pub finished: u64,
    /// Batches applied and published.
    pub applied: u64,
    /// Failed worker batches.
    pub errors: u64,
    /// Age of the active block load in milliseconds.
    pub stream_ms: Option<u64>,
    /// Age of the oldest active scan batch in milliseconds.
    pub batch_ms: Option<u64>,
    /// Age of the oldest pending transaction fetch in milliseconds.
    pub transaction_ms: Option<u64>,
    /// Age of the current result update in milliseconds.
    pub apply_ms: Option<u64>,
    /// Total transaction targets scheduled in this sync session.
    pub targets: u64,
    /// One bounded summary per stage, including work between polls.
    pub timings: Vec<Timing>,
}

/// A stage's latest interval and total worker time, including overlapping workers.
#[derive(Clone, Default)]
pub struct Timing {
    /// Instrumented method or wait.
    pub method: &'static str,
    /// Longest completed duration in microseconds.
    pub max_us: u64,
    /// Start of the longest interval in Unix milliseconds.
    pub max_start: u64,
    /// End of the longest interval in Unix milliseconds.
    pub max_end: u64,
    /// Intervals lasting at least one second.
    pub slow: u64,
    /// Fixed stage name, never derived from wallet data.
    pub name: &'static str,
    /// Most recent completed start, Unix milliseconds.
    pub start: u64,
    /// Most recent end, Unix milliseconds.
    pub end: u64,
    /// Monotonic duration of that interval in microseconds.
    pub last_us: u64,
    /// Total duration of finished intervals in microseconds.
    pub total_us: u64,
    /// Number of finished intervals.
    pub count: u64,
    /// Start of the oldest running interval, Unix milliseconds.
    pub active: Option<u64>,
    /// Monotonic age of the oldest running interval in milliseconds.
    pub age_ms: Option<u64>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Stage {
    BlockStream,
    Batch,
    Transaction,
    Apply,
    OpenStream,
    BlockRead,
    Prepare,
    CompactScan,
    Transactions,
    TransactionRpc,
    Decode,
    LookupBlock,
    ProcessTransaction,
    Witness,
    WalletLock,
    OrderWait,
    Protocol,
    Recovery,
    Height,
    Bounds,
    Verify,
    Discovery,
    Roots,
    Frontier,
    Prioritize,
    Publish,
    FirstBlock,
    Split,
    Handoff,
    BlockRpc,
    TreeRpc,
    RootsRpc,
    AddressRpc,
    UtxoRpc,
    StartScan,
    QueueLoad,
}

impl Stage {
    fn method(self) -> &'static str {
        match self {
            Self::BlockStream => "Loader::run (one load)",
            Self::Batch => "scan",
            Self::Transaction => "get_transaction_and_block_height",
            Self::Apply => "process_scan_results through publish",
            Self::OpenStream => "open_block_stream",
            Self::BlockRead => "block_stream.message (including retries)",
            Self::Prepare => "InitialScanData::new",
            Self::CompactScan => "scan_compact_blocks (including dispatch)",
            Self::Transactions => "scan_transactions",
            Self::TransactionRpc => "get_transaction RPC",
            Self::Decode => "Transaction::read",
            Self::LookupBlock => "wallet block lookup",
            Self::ProcessTransaction => "scan_transaction",
            Self::Witness => "build_located_trees (three pools)",
            Self::OrderWait => "LoadOrder::admit wait",
            Self::WalletLock => "wallet.write lock",
            Self::Recovery => "reset_scan_ranges and rollback",
            Self::Height => "get_chain_height",
            Self::Bounds => "fetch_tree_bounds",
            Self::Verify => "verify scan range",
            Self::Discovery => "address_discovery",
            Self::Roots => "fetch_subtree_roots",
            Self::Frontier => "get_frontiers",
            Self::Prioritize => "prioritize_scan_ranges",
            Self::Publish => "publish_sync_status",
            Self::FirstBlock => "first stream response",
            Self::Split => "ScanTask::split",
            Self::Handoff => "load_sender.send",
            Self::BlockRpc => "get_block RPC",
            Self::TreeRpc => "get_tree_state RPC",
            Self::RootsRpc => "get_subtree_roots RPC",
            Self::AddressRpc => "get_taddress_txs RPC",
            Self::UtxoRpc => "get_address_utxos RPC",
            Self::StartScan => "sync setup",
            Self::QueueLoad => "worker dispatch wait",
            Self::Protocol => "check_lightwallet_protocol_version",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::BlockStream => "Block load",
            Self::Batch => "Batch",
            Self::Transaction => "Transaction request",
            Self::Apply => "Apply and publish",
            Self::OpenStream => "Open block stream",
            Self::BlockRead => "Read block stream",
            Self::Prepare => "Prepare scan",
            Self::CompactScan => "Scan compact blocks",
            Self::Transactions => "Transaction phase",
            Self::TransactionRpc => "Transaction RPC",
            Self::Decode => "Decode transaction",
            Self::LookupBlock => "Look up block",
            Self::ProcessTransaction => "Process transaction",
            Self::Witness => "Build witness trees",
            Self::OrderWait => "Wait for earlier batch",
            Self::WalletLock => "Wait for wallet lock",
            Self::Recovery => "Recover interrupted ranges",
            Self::Height => "Get chain height",
            Self::Bounds => "Fetch tree bounds",
            Self::Verify => "Verify previous scan",
            Self::Discovery => "Discover transparent addresses",
            Self::Roots => "Fetch subtree roots",
            Self::Frontier => "Fetch initial frontier",
            Self::Prioritize => "Prioritize scan ranges",
            Self::Publish => "Publish sync status",
            Self::FirstBlock => "Wait for first block after open",
            Self::Split => "Split block load",
            Self::Handoff => "Queue load for scanner",
            Self::BlockRpc => "Get single block RPC",
            Self::TreeRpc => "Get tree state RPC",
            Self::RootsRpc => "Subtree roots RPC",
            Self::AddressRpc => "Address history RPC",
            Self::UtxoRpc => "Unspent outputs RPC",
            Self::StartScan => "Start through initial scan setup",
            Self::QueueLoad => "Wait for worker dispatch",
            Self::Protocol => "Check server protocol",
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Diagnostics {
    /// Set the session for the duration of the sync future.
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        if let Ok(mut state) = self.0.lock() {
            if state.counters.started == 0 {
                state.counters.started = now_ms();
            }
        }
        CURRENT.scope(self, future).await
    }

    /// Sample the session independently of the wallet write lock.
    pub fn snapshot(&self) -> Counters {
        let Ok(state) = self.0.lock() else {
            return Counters::default();
        };
        let mut timings = state.counters.timings.clone();
        for (_, stage, start, wall) in &state.active {
            if let Some(t) = timings
                .iter_mut()
                .find(|t| t.name == stage.name() && t.active.is_none())
            {
                t.active = Some(*wall);
                t.age_ms = Some(start.elapsed().as_millis() as u64);
            }
        }
        let age = |stage| {
            state
                .active
                .iter()
                .find(|(_, s, _, _)| *s == stage)
                .map(|(_, _, start, _)| start.elapsed().as_millis() as u64)
        };
        let calls = state.active.iter().map(|(id, stage, start, wall)| Call {
            id: *id, method: stage.method(), start: *wall, end: None, us: start.elapsed().as_micros() as u64,
        }).chain(state.recent.iter().rev().cloned()).collect();
        Counters {
            calls,
            timings,
            stream_ms: age(Stage::BlockStream),
            batch_ms: age(Stage::Batch),
            transaction_ms: age(Stage::Transaction),
            apply_ms: age(Stage::Apply),
            ..state.counters.clone()
        }
    }
}

pub(crate) fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match CURRENT.try_with(Clone::clone) {
        Ok(session) => tokio::spawn(session.scope(future)),
        Err(_) => tokio::spawn(future),
    }
}

pub(crate) fn update(f: impl FnOnce(&mut Counters)) {
    let _ = CURRENT.try_with(|session| {
        if let Ok(mut state) = session.0.lock() {
            f(&mut state.counters);
        }
    });
}

pub(crate) struct Operation(Diagnostics, u64);

impl std::fmt::Debug for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Operation").field(&self.1).finish()
    }
}

pub(crate) fn start(stage: Stage) -> Option<Operation> {
    if matches!(
        stage,
        Stage::CompactScan | Stage::Prepare | Stage::Transactions | Stage::Witness
    ) {
        let _ = BATCH.try_with(|key| phase(*key, stage.name()));
    }
    let session = CURRENT.try_with(Clone::clone).ok()?;
    let mut state = session.0.lock().ok()?;
    state.next += 1;
    let id = state.next;
    if !state
        .counters
        .timings
        .iter()
        .any(|t| t.name == stage.name())
    {
        state.counters.timings.push(Timing {
            name: stage.name(),
            method: stage.method(),
            ..Default::default()
        });
    }
    state.active.push((id, stage, Instant::now(), now_ms()));
    drop(state);
    Some(Operation(session, id))
}

impl Drop for Operation {
    fn drop(&mut self) {
        let Self(session, id) = self;
        if let Ok(mut state) = session.0.lock() {
            if let Some(index) = state.active.iter().position(|(key, _, _, _)| key == id) {
                let (_, stage, start, wall) = state.active.remove(index);
                let end = now_ms();
                let us = start.elapsed().as_micros() as u64;
                if state.recent.len() >= 192 { state.recent.pop_front(); }
                state.recent.push_back(Call { id: *id, method: stage.method(), start: wall, end: Some(end), us });
                if let Some(t) = state
                    .counters
                    .timings
                    .iter_mut()
                    .find(|t| t.name == stage.name())
                {
                    t.start = wall;
                    t.end = end;
                    t.last_us = us;
                    if t.count == 0 || t.last_us > t.max_us {
                        t.max_us = t.last_us;
                        t.max_start = wall;
                        t.max_end = t.end;
                    }
                    t.slow += u64::from(t.last_us >= 1_000_000);
                    t.total_us += t.last_us;
                    t.count += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn completed_intervals_survive_between_polls() {
        let session = Diagnostics::default();
        session
            .clone()
            .scope(async {
                for _ in 0..3 {
                    let _timer = start(Stage::TransactionRpc);
                    assert!(session.snapshot().timings[0].active.is_some());
                }
            })
            .await;
        let snapshot = session.snapshot();
        assert_eq!(snapshot.timings.len(), 1);
        let timing = &snapshot.timings[0];
        assert_eq!(timing.count, 3);
        assert!(timing.start > 0 && timing.end >= timing.start);
        assert!(timing.total_us >= timing.last_us);
        assert!(timing.max_us >= timing.last_us && timing.max_us <= timing.total_us);
        assert!(timing.max_start > 0 && timing.max_end >= timing.max_start);
        assert!(timing.active.is_none());
    }

    #[tokio::test]
    async fn keeps_worker_progress_separate_and_bounded() {
        let session = Diagnostics::default();
        session
            .clone()
            .scope(async {
                for n in 0..15 {
                    batch_scope((n, 1), 200, 1, async {
                        batch_update(|b| b.fetched = n);
                    })
                    .await;
                    if n != 0 {
                        phase((n, 1), "Published");
                    }
                }
            })
            .await;
        let d = session.snapshot();
        assert_eq!(d.batches.len(), 12);
        assert_eq!(d.batches[0].task, 0);
        assert_eq!(d.batches[11].fetched, 14);
        assert!(d.batches[11].applied.is_some());
    }

    #[tokio::test]
    async fn cancelling_a_worker_clears_only_its_session_timer()
    -> Result<(), tokio::sync::oneshot::error::RecvError> {
        let session = Diagnostics::default();
        let (ready, started) = tokio::sync::oneshot::channel();
        let worker = session
            .clone()
            .scope(async {
                spawn(async move {
                    let _request = start(Stage::Transaction);
                    update(|d| d.blocks += 1);
                    let _ = ready.send(());
                    std::future::pending::<()>().await;
                })
            })
            .await;
        started.await?;
        assert!(session.snapshot().transaction_ms.is_some());
        assert_eq!(Diagnostics::default().snapshot().blocks, 0);
        worker.abort();
        let _ = worker.await;
        assert_eq!(session.snapshot().transaction_ms, None);
        assert_eq!(session.snapshot().blocks, 1);
        Ok(())
    }
}
