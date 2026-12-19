use neovm_core::emacs_core::intern::resolve_sym;
use neovm_core::emacs_core::load::apply_runtime_startup_state;
use neovm_core::emacs_core::{self, Context, EvalError};
use neovm_core::{TaskHandle, TaskScheduler, TaskStatus};
use neovm_host_abi::{
    Affinity, ChannelId, LispValue, SelectOp, SelectResult, ShutdownOrder, Signal, TaskError,
    TaskOptions, TaskPriority,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

pub const CORE_BACKEND: &str = neovm_core::CORE_BACKEND;

type ExecuteFn =
    dyn Fn(&LispValue, &TaskOptions, &TaskContext) -> Result<LispValue, TaskError> + Send + Sync;
type ElispFactoryFn = dyn Fn() -> Result<Box<Context>, WorkerStartError> + Send + Sync;

/// Only factories and host executors travel to workers. An Elisp factory
/// returns its owner-local Context after being invoked on that worker.
#[derive(Clone)]
enum Executor {
    Shared(Arc<ExecuteFn>),
    Elisp(Arc<ElispFactoryFn>),
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shared(executor) => f
                .debug_struct("Shared")
                .field("strong_count", &Arc::strong_count(executor))
                .finish(),
            Self::Elisp(factory) => f
                .debug_struct("Elisp")
                .field("factory_strong_count", &Arc::strong_count(factory))
                .finish(),
        }
    }
}

static_assertions::assert_impl_all!(Executor: Send, Sync, std::fmt::Debug);

/// One worker's executor. Lisp state persists across its tasks, and its
/// Context, registries and installed TLS never leave this owner thread.
enum LocalExecutor {
    Shared(Arc<ExecuteFn>),
    Elisp(Box<Context>),
}

impl std::fmt::Debug for LocalExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shared(executor) => f
                .debug_struct("Shared")
                .field("strong_count", &Arc::strong_count(executor))
                .finish(),
            Self::Elisp(_) => f
                .debug_struct("Elisp")
                .field("owner_thread", &thread::current().id())
                .finish(),
        }
    }
}

static_assertions::assert_impl_all!(LocalExecutor: std::fmt::Debug);
static_assertions::assert_not_impl_any!(LocalExecutor: Send, Sync);

impl LocalExecutor {
    fn initialize(executor: Executor) -> Result<Self, WorkerStartError> {
        match executor {
            Executor::Shared(executor) => Ok(Self::Shared(executor)),
            Executor::Elisp(factory) => {
                let mut evaluator = factory()?;
                evaluator.setup_thread_locals();
                Ok(Self::Elisp(evaluator))
            }
        }
    }

    fn execute(
        &mut self,
        form: &LispValue,
        opts: &TaskOptions,
        context: &TaskContext,
    ) -> Result<LispValue, TaskError> {
        match self {
            Self::Shared(executor) => executor(form, opts, context),
            Self::Elisp(evaluator) => execute_elisp(evaluator, form),
        }
    }

    fn finish(self) -> Result<(), neovm_core::emacs_core::eval::ContextShutdownError> {
        match self {
            Self::Shared(_) => Ok(()),
            Self::Elisp(evaluator) => evaluator.shutdown(),
        }
    }
}

/// Failure to establish the worker owners before task execution.
#[derive(Debug, thiserror::Error)]
pub enum WorkerStartError {
    #[error("the Lisp executor requires at least one configured worker")]
    NoWorkers,
    #[error("the Lisp executor already has an owner")]
    AlreadyStarted,
    #[error("worker thread creation failed: {0}")]
    ThreadSpawn(#[source] std::io::Error),
    #[error("Lisp worker initialization failed: {0}")]
    Initialization(String),
    #[error("worker initialization panicked")]
    InitializationPanicked,
    #[error("worker exited before reporting initialization")]
    InitializationChannelClosed,
}

static_assertions::assert_impl_all!(WorkerStartError: Send, Sync, std::fmt::Debug, std::error::Error);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    /// Pool width for host executors. Lisp requires a positive value and uses
    /// one permanent owner of its existing shared, serialized evaluator.
    pub threads: usize,
    pub queue_capacity: usize,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            threads: 1,
            queue_capacity: 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuntimeStats {
    pub enqueued: u64,
    pub dequeued: u64,
    pub completed: u64,
    pub cancelled: u64,
    pub rejected_closed: u64,
    pub rejected_full: u64,
    pub rejected_affinity: u64,
}

#[derive(Default)]
struct RuntimeMetrics {
    enqueued: AtomicU64,
    dequeued: AtomicU64,
    completed: AtomicU64,
    cancelled: AtomicU64,
    rejected_closed: AtomicU64,
    rejected_full: AtomicU64,
    rejected_affinity: AtomicU64,
}

impl RuntimeMetrics {
    fn snapshot(&self) -> RuntimeStats {
        RuntimeStats {
            enqueued: self.enqueued.load(Ordering::Relaxed),
            dequeued: self.dequeued.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            rejected_closed: self.rejected_closed.load(Ordering::Relaxed),
            rejected_full: self.rejected_full.load(Ordering::Relaxed),
            rejected_affinity: self.rejected_affinity.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TaskContext {
    cancelled: Arc<AtomicBool>,
}

impl TaskContext {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueError {
    Closed,
    QueueFull,
    MainAffinityUnsupported,
}

#[derive(Debug)]
struct TaskEntry {
    form: LispValue,
    opts: TaskOptions,
    context: TaskContext,
    status: Mutex<TaskStatus>,
    result: Mutex<Option<Result<LispValue, TaskError>>>,
    done: Condvar,
}

impl TaskEntry {
    fn new(form: LispValue, opts: TaskOptions) -> Self {
        Self {
            form,
            opts,
            context: TaskContext {
                cancelled: Arc::new(AtomicBool::new(false)),
            },
            status: Mutex::new(TaskStatus::Queued),
            result: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    fn status(&self) -> TaskStatus {
        *self.status.lock().expect("task status mutex poisoned")
    }

    fn mark_running(&self) -> bool {
        let mut status = self.status.lock().expect("task status mutex poisoned");
        if *status == TaskStatus::Queued {
            *status = TaskStatus::Running;
            true
        } else {
            false
        }
    }

    fn mark_cancelled(&self) -> bool {
        let mut status = self.status.lock().expect("task status mutex poisoned");
        match *status {
            TaskStatus::Completed | TaskStatus::Cancelled => false,
            TaskStatus::Queued | TaskStatus::Running => {
                *status = TaskStatus::Cancelled;
                let mut result = self.result.lock().expect("task result mutex poisoned");
                *result = Some(Err(TaskError::Cancelled));
                drop(result);
                self.done.notify_all();
                true
            }
        }
    }

    fn mark_completed_with(&self, result: Result<LispValue, TaskError>) -> bool {
        let mut status = self.status.lock().expect("task status mutex poisoned");
        match *status {
            TaskStatus::Cancelled | TaskStatus::Completed => false,
            TaskStatus::Queued | TaskStatus::Running => {
                *status = if matches!(result, Err(TaskError::Cancelled)) {
                    TaskStatus::Cancelled
                } else {
                    TaskStatus::Completed
                };
                let mut slot = self.result.lock().expect("task result mutex poisoned");
                *slot = Some(result);
                drop(slot);
                self.done.notify_all();
                true
            }
        }
    }

    fn finished_result(&self) -> Option<Result<LispValue, TaskError>> {
        let status = self.status();
        match status {
            TaskStatus::Queued | TaskStatus::Running => None,
            TaskStatus::Cancelled | TaskStatus::Completed => {
                let stored = self.result.lock().expect("task result mutex poisoned");
                stored.clone().or_else(|| {
                    if status == TaskStatus::Cancelled {
                        Some(Err(TaskError::Cancelled))
                    } else {
                        Some(Ok(LispValue::default()))
                    }
                })
            }
        }
    }
}

#[derive(Default)]
struct QueueState {
    interactive: VecDeque<TaskHandle>,
    default: VecDeque<TaskHandle>,
    background: VecDeque<TaskHandle>,
    closed: bool,
}

impl QueueState {
    fn len(&self) -> usize {
        self.interactive.len() + self.default.len() + self.background.len()
    }

    fn is_empty(&self) -> bool {
        self.interactive.is_empty() && self.default.is_empty() && self.background.is_empty()
    }

    fn push(&mut self, handle: TaskHandle, priority: TaskPriority) {
        match priority {
            TaskPriority::Interactive => self.interactive.push_back(handle),
            TaskPriority::Default => self.default.push_back(handle),
            TaskPriority::Background => self.background.push_back(handle),
        }
    }

    fn pop(&mut self) -> Option<TaskHandle> {
        self.interactive
            .pop_front()
            .or_else(|| self.default.pop_front())
            .or_else(|| self.background.pop_front())
    }
}

#[derive(Default)]
struct SharedQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelError {
    Closed,
    TimedOut,
}

#[derive(Default)]
struct ChannelState {
    queue: VecDeque<LispValue>,
    closed: bool,
}

struct Channel {
    state: Mutex<ChannelState>,
    space_or_data: Condvar,
    capacity: usize,
}

impl Channel {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(ChannelState::default()),
            space_or_data: Condvar::new(),
            // Unbuffered channels require rendezvous semantics; keep this first
            // implementation bounded-buffer only.
            capacity: capacity.max(1),
        }
    }

    fn try_send(&self, value: LispValue) -> Result<(), ChannelError> {
        let mut state = self.state.lock().expect("channel mutex poisoned");
        if state.closed {
            return Err(ChannelError::Closed);
        }
        if state.queue.len() >= self.capacity {
            return Err(ChannelError::TimedOut);
        }

        state.queue.push_back(value);
        drop(state);
        self.space_or_data.notify_one();
        Ok(())
    }

    fn try_recv(&self) -> Result<Option<LispValue>, ChannelError> {
        let mut state = self.state.lock().expect("channel mutex poisoned");
        if let Some(value) = state.queue.pop_front() {
            drop(state);
            self.space_or_data.notify_one();
            return Ok(Some(value));
        }
        if state.closed {
            return Ok(None);
        }
        Err(ChannelError::TimedOut)
    }

    fn send(&self, value: LispValue, timeout: Option<Duration>) -> Result<(), ChannelError> {
        let mut state = self.state.lock().expect("channel mutex poisoned");
        if state.closed {
            return Err(ChannelError::Closed);
        }
        if state.queue.len() < self.capacity {
            state.queue.push_back(value);
            drop(state);
            self.space_or_data.notify_one();
            return Ok(());
        }

        let Some(timeout) = timeout else {
            return Err(ChannelError::TimedOut);
        };
        let deadline = Instant::now() + timeout;
        let pending = value;

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(ChannelError::TimedOut);
            }
            let wait_for = deadline.saturating_duration_since(now);
            let (next_state, wait_result) = self
                .space_or_data
                .wait_timeout(state, wait_for)
                .expect("channel condvar wait failed");
            state = next_state;

            if state.closed {
                return Err(ChannelError::Closed);
            }

            if state.queue.len() < self.capacity {
                state.queue.push_back(pending);
                drop(state);
                self.space_or_data.notify_one();
                return Ok(());
            }

            if wait_result.timed_out() {
                return Err(ChannelError::TimedOut);
            }
        }
    }

    fn recv(&self, timeout: Option<Duration>) -> Result<Option<LispValue>, ChannelError> {
        let mut state = self.state.lock().expect("channel mutex poisoned");
        if let Some(value) = state.queue.pop_front() {
            drop(state);
            self.space_or_data.notify_one();
            return Ok(Some(value));
        }
        if state.closed {
            return Ok(None);
        }

        let Some(timeout) = timeout else {
            return Err(ChannelError::TimedOut);
        };
        let deadline = Instant::now() + timeout;

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(ChannelError::TimedOut);
            }
            let wait_for = deadline.saturating_duration_since(now);
            let (next_state, wait_result) = self
                .space_or_data
                .wait_timeout(state, wait_for)
                .expect("channel condvar wait failed");
            state = next_state;

            if let Some(value) = state.queue.pop_front() {
                drop(state);
                self.space_or_data.notify_one();
                return Ok(Some(value));
            }
            if state.closed {
                return Ok(None);
            }

            if wait_result.timed_out() {
                return Err(ChannelError::TimedOut);
            }
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("channel mutex poisoned");
        state.closed = true;
        drop(state);
        self.space_or_data.notify_all();
    }
}

#[derive(Default)]
struct ChannelEvents {
    version: Mutex<u64>,
    changed: Condvar,
}

impl ChannelEvents {
    fn snapshot(&self) -> u64 {
        *self.version.lock().expect("channel event mutex poisoned")
    }

    fn notify(&self) {
        let mut version = self.version.lock().expect("channel event mutex poisoned");
        *version = version.wrapping_add(1);
        drop(version);
        self.changed.notify_all();
    }

    fn wait_for_change(&self, last_seen: u64, timeout: Duration) -> Option<u64> {
        let start = Instant::now();
        let mut state = self.version.lock().expect("channel event mutex poisoned");
        if *state != last_seen {
            return Some(*state);
        }

        let mut remaining = timeout;
        loop {
            let (next_state, wait_result) = self
                .changed
                .wait_timeout(state, remaining)
                .expect("channel event condvar wait failed");
            state = next_state;
            if *state != last_seen {
                return Some(*state);
            }
            if wait_result.timed_out() {
                return None;
            }

            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return None;
            }
            remaining = timeout.saturating_sub(elapsed);
        }
    }
}

pub struct WorkerRuntime {
    config: WorkerConfig,
    next_task: AtomicU64,
    next_channel: AtomicU64,
    select_cursor: AtomicU64,
    queue: Arc<SharedQueue>,
    tasks: Arc<RwLock<HashMap<u64, Arc<TaskEntry>>>>,
    finished: Arc<Mutex<VecDeque<u64>>>,
    channels: Arc<RwLock<HashMap<u64, Arc<Channel>>>>,
    channel_events: Arc<ChannelEvents>,
    metrics: Arc<RuntimeMetrics>,
    executor: Executor,
    elisp_started: AtomicBool,
    /// The first exit a task ordered, if any. Latched rather than merely
    /// returned to that task's awaiter: a host must be able to obey a
    /// kill-emacs it never awaited.
    shutdown: Arc<Mutex<Option<ShutdownOrder>>>,
}

static_assertions::assert_impl_all!(WorkerRuntime: Send, Sync);

impl WorkerRuntime {
    pub fn new(config: WorkerConfig) -> Self {
        Self::with_executor(config, |form, _opts, _ctx| Ok(form.clone()))
    }

    /// Configure one shared Lisp state without constructing a Context or
    /// changing the caller's TLS. Its Context is created by the worker start
    /// operation on the thread that will own it for its entire lifetime.
    pub fn with_elisp_executor(config: WorkerConfig) -> Self {
        Self::with_executor_factory(config, Executor::Elisp(Arc::new(create_elisp_context)))
    }

    pub fn with_executor<F>(config: WorkerConfig, executor: F) -> Self
    where
        F: Fn(&LispValue, &TaskOptions, &TaskContext) -> Result<LispValue, TaskError>
            + Send
            + Sync
            + 'static,
    {
        Self::with_executor_factory(config, Executor::Shared(Arc::new(executor)))
    }

    fn with_executor_factory(config: WorkerConfig, executor: Executor) -> Self {
        Self {
            config,
            next_task: AtomicU64::new(1),
            next_channel: AtomicU64::new(1),
            select_cursor: AtomicU64::new(0),
            queue: Arc::new(SharedQueue::default()),
            tasks: Arc::new(RwLock::new(HashMap::new())),
            finished: Arc::new(Mutex::new(VecDeque::new())),
            channels: Arc::new(RwLock::new(HashMap::new())),
            channel_events: Arc::new(ChannelEvents::default()),
            metrics: Arc::new(RuntimeMetrics::default()),
            executor,
            elisp_started: AtomicBool::new(false),
            shutdown: Arc::new(Mutex::new(None)),
        }
    }

    pub fn config(&self) -> WorkerConfig {
        self.config
    }

    pub fn stats(&self) -> RuntimeStats {
        self.metrics.snapshot()
    }

    fn enqueue_finished(&self, handle: TaskHandle) {
        let mut finished = self.finished.lock().expect("finished queue mutex poisoned");
        finished.push_back(handle.0);
    }

    pub fn reap_finished(&self, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }

        let mut to_reap = Vec::with_capacity(limit);
        {
            let mut finished = self.finished.lock().expect("finished queue mutex poisoned");
            for _ in 0..limit {
                let Some(handle) = finished.pop_front() else {
                    break;
                };
                to_reap.push(handle);
            }
        }

        if to_reap.is_empty() {
            return 0;
        }

        let mut reaped = 0;
        let mut tasks = self.tasks.write().expect("tasks map rwlock poisoned");
        for handle in to_reap {
            let should_remove = tasks
                .get(&handle)
                .map(|task| matches!(task.status(), TaskStatus::Completed | TaskStatus::Cancelled))
                .unwrap_or(false);
            if should_remove {
                tasks.remove(&handle);
                reaped += 1;
            }
        }
        reaped
    }

    pub fn make_channel(&self, capacity: usize) -> ChannelId {
        let id = ChannelId(self.next_channel.fetch_add(1, Ordering::Relaxed));
        let mut channels = self.channels.write().expect("channels map rwlock poisoned");
        channels.insert(id.0, Arc::new(Channel::new(capacity)));
        id
    }

    pub fn close_channel(&self, id: ChannelId) -> bool {
        let channel = {
            let channels = self.channels.read().expect("channels map rwlock poisoned");
            channels.get(&id.0).cloned()
        };
        let Some(channel) = channel else {
            return false;
        };
        channel.close();
        self.channel_events.notify();
        true
    }

    pub fn channel_send(
        &self,
        id: ChannelId,
        value: LispValue,
        timeout: Option<Duration>,
    ) -> Result<(), Signal> {
        let channel = {
            let channels = self.channels.read().expect("channels map rwlock poisoned");
            channels.get(&id.0).cloned()
        }
        .ok_or_else(|| Signal {
            symbol: "channel-not-found".to_string(),
            data: None,
        })?;

        channel
            .send(value, timeout)
            .map_err(channel_error_to_signal)?;
        self.channel_events.notify();
        Ok(())
    }

    pub fn channel_recv(
        &self,
        id: ChannelId,
        timeout: Option<Duration>,
    ) -> Result<Option<LispValue>, Signal> {
        let channel = {
            let channels = self.channels.read().expect("channels map rwlock poisoned");
            channels.get(&id.0).cloned()
        }
        .ok_or_else(|| Signal {
            symbol: "channel-not-found".to_string(),
            data: None,
        })?;

        let value = channel.recv(timeout).map_err(channel_error_to_signal)?;
        if value.is_some() {
            self.channel_events.notify();
        }
        Ok(value)
    }

    pub fn spawn(&self, form: LispValue, opts: TaskOptions) -> Result<TaskHandle, EnqueueError> {
        if opts.affinity == Affinity::MainOnly {
            self.metrics
                .rejected_affinity
                .fetch_add(1, Ordering::Relaxed);
            return Err(EnqueueError::MainAffinityUnsupported);
        }

        let handle = TaskHandle(self.next_task.fetch_add(1, Ordering::Relaxed));
        let priority = opts.priority;
        let task = Arc::new(TaskEntry::new(form, opts));

        {
            let mut state = self
                .queue
                .state
                .lock()
                .expect("worker queue mutex poisoned");
            if state.closed {
                self.metrics.rejected_closed.fetch_add(1, Ordering::Relaxed);
                return Err(EnqueueError::Closed);
            }
            if state.len() >= self.config.queue_capacity {
                self.metrics.rejected_full.fetch_add(1, Ordering::Relaxed);
                return Err(EnqueueError::QueueFull);
            }

            // Register task before releasing the queue lock so workers cannot
            // observe a handle that has no task entry yet.
            let mut tasks = self.tasks.write().expect("tasks map rwlock poisoned");
            tasks.insert(handle.0, task);
            state.push(handle, priority);
        }

        self.metrics.enqueued.fetch_add(1, Ordering::Relaxed);
        self.queue.ready.notify_one();
        Ok(handle)
    }

    pub fn cancel(&self, handle: TaskHandle) -> bool {
        let task = {
            let tasks = self.tasks.read().expect("tasks map rwlock poisoned");
            tasks.get(&handle.0).cloned()
        };

        let Some(task) = task else {
            return false;
        };

        task.context.cancel();
        if task.mark_cancelled() {
            self.metrics.cancelled.fetch_add(1, Ordering::Relaxed);
            self.enqueue_finished(handle);
        }
        true
    }

    pub fn task_status(&self, handle: TaskHandle) -> Option<TaskStatus> {
        let tasks = self.tasks.read().expect("tasks map rwlock poisoned");
        tasks.get(&handle.0).map(|entry| entry.status())
    }

    /// The exit a task ordered through kill-emacs, if one has. A host polls
    /// this (or reads [`TaskError::Shutdown`] from an await) and exits the
    /// process with the code; the runtime cannot exit on the host's behalf.
    pub fn shutdown_request(&self) -> Option<ShutdownOrder> {
        *self.shutdown.lock().expect("shutdown latch mutex poisoned")
    }

    pub fn close(&self) {
        let mut state = self
            .queue
            .state
            .lock()
            .expect("worker queue mutex poisoned");
        state.closed = true;
        drop(state);
        self.queue.ready.notify_all();
    }

    pub fn start_dummy_workers(&self) -> Vec<thread::JoinHandle<()>> {
        self.try_start_workers().expect("worker initialization")
    }

    /// Start workers and wait for each new owner to report readiness.
    ///
    /// Custom host executors use the configured pool width. Lisp tasks retain
    /// their existing serialized, shared-state semantics through one stationary
    /// Context owner; the former shared evaluator mutex already serialized
    /// these tasks. A Lisp runtime admits only one owner for its lifetime.
    /// A future shared-World factory can construct one Context per mutator;
    /// creating independent heaps here would lose definitions between tasks.
    ///
    /// # Errors
    /// Returns an error if an owner cannot be constructed or a Lisp owner was
    /// already started. An initialization failure closes the queue and gives
    /// queued tasks a failure result before returning to the caller.
    pub fn try_start_workers(&self) -> Result<Vec<thread::JoinHandle<()>>, WorkerStartError> {
        let is_elisp = matches!(&self.executor, Executor::Elisp(_));
        let worker_count = if is_elisp {
            if self.config.threads == 0 {
                let err = WorkerStartError::NoWorkers;
                self.fail_startup(&err);
                return Err(err);
            }
            self.elisp_started
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| WorkerStartError::AlreadyStarted)?;
            1
        } else {
            self.config.threads
        };

        let mut joins: Vec<thread::JoinHandle<()>> = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let queue = Arc::clone(&self.queue);
            let tasks = Arc::clone(&self.tasks);
            let finished = Arc::clone(&self.finished);
            let metrics = Arc::clone(&self.metrics);
            let executor = self.executor.clone();
            let shutdown = Arc::clone(&self.shutdown);
            let (ready, readiness) = std::sync::mpsc::sync_channel(1);
            let worker = thread::Builder::new().spawn(move || {
                // No Context has crossed the spawn boundary. Its construction
                // and all TLS installation happen in this closure.
                // An initialization panic publishes no local executor; the
                // caller closes the queue and completes its pending tasks.
                let initialization = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    LocalExecutor::initialize(executor)
                }));
                let mut executor = match initialization {
                    Ok(Ok(executor)) => executor,
                    Ok(Err(err)) => {
                        let _ = ready.send(Err(err));
                        return;
                    }
                    Err(_) => {
                        let _ = ready.send(Err(WorkerStartError::InitializationPanicked));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    executor.finish().expect("worker shutdown");
                    return;
                }
                loop {
                    let handle = {
                        let mut state = queue.state.lock().expect("worker queue mutex poisoned");
                        while state.is_empty() && !state.closed {
                            state = queue
                                .ready
                                .wait(state)
                                .expect("worker queue condvar wait failed");
                        }

                        if state.closed && state.is_empty() {
                            break;
                        }

                        state.pop()
                    };

                    let Some(handle) = handle else {
                        continue;
                    };
                    metrics.dequeued.fetch_add(1, Ordering::Relaxed);

                    let task = {
                        let tasks = tasks.read().expect("tasks map rwlock poisoned");
                        tasks.get(&handle.0).cloned()
                    };

                    let Some(task) = task else {
                        continue;
                    };

                    if task.context.is_cancelled() {
                        if task.mark_cancelled() {
                            metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                            let mut done = finished.lock().expect("finished queue mutex poisoned");
                            done.push_back(handle.0);
                        }
                        continue;
                    }

                    if !task.mark_running() {
                        continue;
                    }

                    let execution = executor.execute(&task.form, &task.opts, &task.context);
                    let was_cancelled = matches!(execution, Err(TaskError::Cancelled));
                    if let Err(TaskError::Shutdown(order)) = &execution {
                        // The process was told to exit. That outranks every
                        // queued task, so the runtime latches the order and
                        // stops taking work; the host reads it back through
                        // shutdown_request and performs the exit. Awaiters of
                        // this task still see the order as its outcome.
                        let mut latched = shutdown.lock().expect("shutdown latch mutex poisoned");
                        if latched.is_none() {
                            *latched = Some(*order);
                        }
                        drop(latched);
                        let mut state = queue.state.lock().expect("worker queue mutex poisoned");
                        state.closed = true;
                        drop(state);
                        queue.ready.notify_all();
                    }

                    if task.context.is_cancelled() {
                        if task.mark_cancelled() {
                            metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                            let mut done = finished.lock().expect("finished queue mutex poisoned");
                            done.push_back(handle.0);
                        }
                    } else if task.mark_completed_with(execution) {
                        if was_cancelled {
                            metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                        } else {
                            metrics.completed.fetch_add(1, Ordering::Relaxed);
                        }
                        let mut done = finished.lock().expect("finished queue mutex poisoned");
                        done.push_back(handle.0);
                    }
                }
                // This explicit lifecycle boundary may wait and reports any
                // marker failure through the worker's JoinHandle. Drop stays
                // non-blocking and cannot be the first completion boundary.
                executor.finish().expect("worker shutdown");
            });
            let worker = match worker {
                Ok(worker) => worker,
                Err(err) => {
                    let err = WorkerStartError::ThreadSpawn(err);
                    self.fail_startup(&err);
                    for worker in joins {
                        let _ = worker.join();
                    }
                    return Err(err);
                }
            };
            match readiness.recv() {
                Ok(Ok(())) => joins.push(worker),
                outcome => {
                    let err = match outcome {
                        Ok(Err(err)) => err,
                        Err(_) => WorkerStartError::InitializationChannelClosed,
                        Ok(Ok(())) => unreachable!(),
                    };
                    self.fail_startup(&err);
                    let _ = worker.join();
                    for worker in joins {
                        let _ = worker.join();
                    }
                    return Err(err);
                }
            }
        }
        Ok(joins)
    }

    fn fail_startup(&self, err: &WorkerStartError) {
        let pending = {
            let mut state = self
                .queue
                .state
                .lock()
                .expect("worker queue mutex poisoned");
            state.closed = true;
            let mut pending = Vec::with_capacity(state.len());
            while let Some(handle) = state.pop() {
                pending.push(handle);
            }
            pending
        };
        self.queue.ready.notify_all();
        for handle in pending {
            let task = {
                let tasks = self.tasks.read().expect("tasks map rwlock poisoned");
                tasks.get(&handle.0).cloned()
            };
            if let Some(task) = task {
                let result = Err(TaskError::Failed(Signal {
                    symbol: "worker-startup-failed".to_string(),
                    data: Some(err.to_string()),
                }));
                if task.mark_completed_with(result) {
                    self.metrics.completed.fetch_add(1, Ordering::Relaxed);
                    self.enqueue_finished(handle);
                }
            }
        }
    }

    fn task_await_result(
        &self,
        handle: TaskHandle,
        timeout: Option<Duration>,
    ) -> Result<LispValue, TaskError> {
        let task = {
            let tasks = self.tasks.read().expect("tasks map rwlock poisoned");
            tasks.get(&handle.0).cloned()
        };

        let Some(task) = task else {
            return Err(TaskError::TimedOut);
        };

        if let Some(result) = task.finished_result() {
            return result;
        }

        let mut status = task.status.lock().expect("task status mutex poisoned");
        match timeout {
            None => loop {
                match *status {
                    TaskStatus::Completed | TaskStatus::Cancelled => {
                        drop(status);
                        return task.finished_result().unwrap_or(Err(TaskError::TimedOut));
                    }
                    TaskStatus::Queued | TaskStatus::Running => {
                        status = task
                            .done
                            .wait(status)
                            .expect("task completion condvar wait failed");
                    }
                }
            },
            Some(timeout) => {
                let start = Instant::now();
                let mut remaining = timeout;
                loop {
                    match *status {
                        TaskStatus::Completed | TaskStatus::Cancelled => {
                            drop(status);
                            return task.finished_result().unwrap_or(Err(TaskError::TimedOut));
                        }
                        TaskStatus::Queued | TaskStatus::Running => {}
                    }

                    let (next_status, wait_result) = task
                        .done
                        .wait_timeout(status, remaining)
                        .expect("task completion condvar wait failed");
                    status = next_status;
                    if wait_result.timed_out() {
                        match *status {
                            TaskStatus::Completed | TaskStatus::Cancelled => {
                                drop(status);
                                return task.finished_result().unwrap_or(Err(TaskError::TimedOut));
                            }
                            TaskStatus::Queued | TaskStatus::Running => {
                                return Err(TaskError::TimedOut);
                            }
                        }
                    }

                    let elapsed = start.elapsed();
                    if elapsed >= timeout {
                        match *status {
                            TaskStatus::Completed | TaskStatus::Cancelled => {
                                drop(status);
                                return task.finished_result().unwrap_or(Err(TaskError::TimedOut));
                            }
                            TaskStatus::Queued | TaskStatus::Running => {
                                return Err(TaskError::TimedOut);
                            }
                        }
                    }
                    remaining = timeout.saturating_sub(elapsed);
                }
            }
        }
    }

    fn select_once(&self, ops: &[SelectOp], start: usize) -> Option<SelectResult> {
        if ops.is_empty() {
            return None;
        }

        for offset in 0..ops.len() {
            let index = (start + offset) % ops.len();
            match &ops[index] {
                SelectOp::Recv(channel_id) => {
                    let channel = {
                        let channels = self.channels.read().expect("channels map rwlock poisoned");
                        channels.get(&channel_id.0).cloned()
                    };
                    let Some(channel) = channel else {
                        continue;
                    };

                    match channel.try_recv() {
                        Ok(value) => {
                            if value.is_some() {
                                self.channel_events.notify();
                            }
                            return Some(SelectResult::Ready {
                                op_index: index,
                                value,
                            });
                        }
                        Err(ChannelError::TimedOut) => {}
                        Err(ChannelError::Closed) => {
                            return Some(SelectResult::Cancelled);
                        }
                    }
                }
                SelectOp::Send(channel_id, value) => {
                    let channel = {
                        let channels = self.channels.read().expect("channels map rwlock poisoned");
                        channels.get(&channel_id.0).cloned()
                    };
                    let Some(channel) = channel else {
                        continue;
                    };

                    match channel.try_send(value.clone()) {
                        Ok(()) => {
                            self.channel_events.notify();
                            return Some(SelectResult::Ready {
                                op_index: index,
                                value: None,
                            });
                        }
                        Err(ChannelError::TimedOut) => {}
                        Err(ChannelError::Closed) => {
                            return Some(SelectResult::Cancelled);
                        }
                    }
                }
            }
        }

        None
    }

    fn select_ops(&self, ops: &[SelectOp], timeout: Option<Duration>) -> SelectResult {
        if ops.is_empty() {
            return SelectResult::TimedOut;
        }

        let mut start = (self.select_cursor.fetch_add(1, Ordering::Relaxed) as usize) % ops.len();
        if let Some(result) = self.select_once(ops, start) {
            return result;
        }

        let Some(timeout) = timeout else {
            return SelectResult::TimedOut;
        };

        let deadline = Instant::now() + timeout;
        let mut seen = self.channel_events.snapshot();
        loop {
            let now = Instant::now();
            if now >= deadline {
                return SelectResult::TimedOut;
            }

            if let Some(result) = self.select_once(ops, start) {
                return result;
            }

            let wait_for = deadline.saturating_duration_since(now);
            let Some(next_seen) = self.channel_events.wait_for_change(seen, wait_for) else {
                return SelectResult::TimedOut;
            };
            seen = next_seen;
            start = (start + 1) % ops.len();
        }
    }
}

fn create_elisp_context() -> Result<Box<Context>, WorkerStartError> {
    let mut evaluator = Box::new(
        neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_cached().map_err(|err| {
            WorkerStartError::Initialization(format!("bootstrap evaluator: {err:?}"))
        })?,
    );
    evaluator.setup_thread_locals();
    if let Err(err) = apply_runtime_startup_state(&mut evaluator) {
        // Render while this owner-local evaluator and its error roots are live.
        let failure = format!("runtime startup state: {:?}", eval_error_to_task_error(err));
        let failure = match evaluator.shutdown() {
            Ok(()) => failure,
            Err(err) => format!("{failure}; worker shutdown: {err}"),
        };
        return Err(WorkerStartError::Initialization(failure));
    }
    Ok(evaluator)
}

fn execute_elisp(evaluator: &mut Context, form: &LispValue) -> Result<LispValue, TaskError> {
    let source = std::str::from_utf8(&form.bytes).map_err(|err| {
        TaskError::Failed(Signal {
            symbol: "invalid-read-syntax".to_string(),
            data: Some(err.to_string()),
        })
    })?;

    // The reader uses the owner's interner for symbols and keywords.
    evaluator.setup_thread_locals();
    let mut pos = 0usize;
    let mut last = LispValue::default();
    loop {
        let form = match emacs_core::value_reader::read_one_from_str_live(evaluator, source, pos) {
            Ok(Some((form, next_pos))) => {
                pos = next_pos;
                form
            }
            Ok(None) => break,
            Err(emacs_core::value_reader::LiveReadError::Read(err)) => {
                emacs_core::reader::reset_obarray_after_reader_error(evaluator, &err);
                return Err(TaskError::Failed(Signal {
                    symbol: "invalid-read-syntax".to_string(),
                    data: Some(err.message),
                }));
            }
            Err(emacs_core::value_reader::LiveReadError::CallbackFlow { flow, .. }) => {
                return Err(eval_error_to_task_error(emacs_core::print::map_flow(flow)));
            }
        };
        let form_roots = evaluator.save_specpdl_roots();
        evaluator.push_specpdl_root(form);
        emacs_core::reader::publish_read_symbols(evaluator, form);
        let eval_result = evaluator.eval_form(form);
        evaluator.restore_specpdl_roots(form_roots);
        match eval_result {
            Ok(value) => {
                let value_roots = evaluator.save_specpdl_roots();
                evaluator.push_specpdl_root(value);
                let bytes = emacs_core::print_value_bytes_with_eval(evaluator, &value);
                evaluator.restore_specpdl_roots(value_roots);
                last = LispValue { bytes };
            }
            Err(err) => return Err(eval_error_to_task_error(err)),
        }
    }
    Ok(last)
}

fn enqueue_error_to_signal(err: EnqueueError) -> Signal {
    match err {
        EnqueueError::Closed => Signal {
            symbol: "task-queue-closed".to_string(),
            data: None,
        },
        EnqueueError::QueueFull => Signal {
            symbol: "task-queue-full".to_string(),
            data: None,
        },
        EnqueueError::MainAffinityUnsupported => Signal {
            symbol: "task-main-affinity-unsupported".to_string(),
            data: None,
        },
    }
}

fn channel_error_to_signal(err: ChannelError) -> Signal {
    match err {
        ChannelError::Closed => Signal {
            symbol: "channel-closed".to_string(),
            data: None,
        },
        ChannelError::TimedOut => Signal {
            symbol: "channel-timeout".to_string(),
            data: None,
        },
    }
}

fn eval_error_to_task_error(err: EvalError) -> TaskError {
    match err {
        EvalError::Signal {
            symbol,
            data,
            raw_data,
            ..
        } => {
            let payload = if let Some(raw) = raw_data {
                emacs_core::print_value(&raw)
            } else if data.is_empty() {
                "nil".to_string()
            } else {
                let rendered = data
                    .iter()
                    .map(emacs_core::print_value)
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("({rendered})")
            };
            TaskError::Failed(Signal {
                symbol: resolve_sym(symbol).to_string(),
                data: Some(payload),
            })
        }
        EvalError::UncaughtThrow { tag, value, .. } => TaskError::Failed(Signal {
            symbol: "no-catch".to_string(),
            data: Some(format!(
                "({} {})",
                emacs_core::print_value(&tag),
                emacs_core::print_value(&value)
            )),
        }),
        // GNU exits the process when a Lisp thread calls kill-emacs, so this
        // is not the task's failure -- it is an order. Kept as its own
        // TaskError variant rather than a signal named "kill-emacs" so no
        // host can log it beside an arith-error and keep running; the runtime
        // latches it and stops accepting work.
        EvalError::Shutdown(request) => TaskError::Shutdown(ShutdownOrder {
            exit_code: request.exit_code,
            restart: request.restart,
        }),
    }
}

impl TaskScheduler for WorkerRuntime {
    fn spawn_task(&self, form: LispValue, opts: TaskOptions) -> Result<TaskHandle, Signal> {
        self.spawn(form, opts).map_err(enqueue_error_to_signal)
    }

    fn task_cancel(&self, handle: TaskHandle) -> bool {
        self.cancel(handle)
    }

    fn task_status(&self, handle: TaskHandle) -> Option<TaskStatus> {
        WorkerRuntime::task_status(self, handle)
    }

    fn task_await(
        &self,
        handle: TaskHandle,
        timeout: Option<Duration>,
    ) -> Result<LispValue, TaskError> {
        self.task_await_result(handle, timeout)
    }

    fn select(&self, ops: &[SelectOp], timeout: Option<Duration>) -> SelectResult {
        self.select_ops(ops, timeout)
    }
}

#[cfg(test)]
mod tests;
