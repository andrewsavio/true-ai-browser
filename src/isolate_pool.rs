//! Bounded leases for worker threads that own V8 isolates.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::js_engine::{self, Runtime};
use crate::{BrowserError, Result};

type Job = Box<dyn FnOnce(&mut Runtime) + Send>;

struct Worker {
    commands: mpsc::Sender<Job>,
    ready: Option<oneshot::Receiver<()>>,
    stopped: oneshot::Receiver<()>,
    retirement: Arc<Mutex<Option<Reservation>>>,
}

impl Worker {
    fn spawn(timeout: Duration) -> Result<Self> {
        let (commands, mut queue) = mpsc::channel::<Job>(8);
        let (ready_tx, ready) = oneshot::channel();
        let (stopped_tx, stopped) = oneshot::channel();
        let retirement = Arc::new(Mutex::<Option<Reservation>>::new(None));
        let worker_retirement = retirement.clone();
        std::thread::Builder::new()
            .name("true-ai-v8".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut runtime = Runtime::new(timeout);
                if ready_tx.send(()).is_ok() {
                    while let Some(job) = queue.blocking_recv() {
                        job(&mut runtime);
                    }
                }
                drop(runtime);
                let reservation = worker_retirement
                    .lock()
                    .expect("worker retirement poisoned")
                    .take();
                drop(reservation);
                let _ = stopped_tx.send(());
            })?;
        Ok(Self {
            commands,
            ready: Some(ready),
            stopped,
            retirement,
        })
    }

    async fn wait_ready(&mut self) -> Result<()> {
        if let Some(ready) = self.ready.take() {
            ready.await.map_err(|_| gone())?;
        }
        Ok(())
    }
}

struct Inner {
    ready: Mutex<Vec<Worker>>,
    permits: Arc<Semaphore>,
    warm_slots: usize,
    script_timeout: Duration,
}

#[derive(Clone)]
pub struct IsolatePool {
    inner: Arc<Inner>,
}

#[derive(Debug, Clone)]
pub struct IsolatePoolConfig {
    pub prewarm: usize,
    pub max_sessions: usize,
    /// Deadline for each JavaScript evaluation.
    pub script_timeout: Duration,
}

impl Default for IsolatePoolConfig {
    fn default() -> Self {
        Self {
            prewarm: 2,
            max_sessions: 15,
            script_timeout: Duration::from_millis(500),
        }
    }
}

impl IsolatePool {
    /// Initialize V8 once per process and wait for the initial idle isolates.
    pub async fn new(config: IsolatePoolConfig) -> Result<Self> {
        if config.max_sessions == 0
            || config.max_sessions > 128
            || config.prewarm > config.max_sessions
            || config.script_timeout.is_zero()
            || config.script_timeout > Duration::from_secs(60)
        {
            return Err(BrowserError::config(
                "invalid isolate pool size or script timeout",
            ));
        }
        js_engine::initialize();
        let mut ready = (0..config.prewarm)
            .map(|_| Worker::spawn(config.script_timeout))
            .collect::<Result<Vec<_>>>()?;
        for worker in &mut ready {
            worker.wait_ready().await?;
        }
        Ok(Self {
            inner: Arc::new(Inner {
                ready: Mutex::new(ready),
                permits: Arc::new(Semaphore::new(config.max_sessions)),
                warm_slots: config.prewarm,
                script_timeout: config.script_timeout,
            }),
        })
    }

    pub(crate) async fn checkout(&self) -> Result<Lease> {
        let permit = self
            .inner
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                BrowserError::PoolExhausted("all browser session slots are leased".into())
            })?;
        let warm = self
            .inner
            .ready
            .lock()
            .expect("isolate pool poisoned")
            .pop();
        let worker = match warm {
            Some(worker) => worker,
            None => Worker::spawn(self.inner.script_timeout)?,
        };
        let mut lease = Lease {
            worker: Some(worker),
            reservation: Some(Reservation {
                _permit: permit,
                pool: self.inner.clone(),
            }),
        };
        lease
            .worker
            .as_mut()
            .expect("leased worker")
            .wait_ready()
            .await?;
        Ok(lease)
    }
}

pub(crate) struct Lease {
    worker: Option<Worker>,
    reservation: Option<Reservation>,
}

struct Reservation {
    _permit: OwnedSemaphorePermit,
    pool: Arc<Inner>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        replenish(&self.pool);
    }
}

impl Lease {
    pub(crate) async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Runtime) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, receiver) = oneshot::channel();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        self.worker
            .as_ref()
            .expect("leased worker")
            .commands
            .send(Box::new(move |runtime| {
                if !reply.is_closed() {
                    let _ = reply.send(tracing::dispatcher::with_default(&dispatch, || f(runtime)));
                }
            }))
            .await
            .map_err(|_| gone())?;
        receiver.await.map_err(|_| gone())?
    }

    pub(crate) async fn close(mut self) {
        if let Some(stopped) = self.retire() {
            let _ = stopped.await;
        }
    }

    fn retire(&mut self) -> Option<oneshot::Receiver<()>> {
        let worker = self.worker.take()?;
        // The worker owns the reservation until it disposes the isolate, even
        // when the caller cancels close or drops the session outside Tokio.
        *worker
            .retirement
            .lock()
            .expect("worker retirement poisoned") = self.reservation.take();
        drop(worker.commands);
        Some(worker.stopped)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.retire();
    }
}

fn replenish(pool: &Inner) {
    let mut idle = pool.ready.lock().expect("isolate pool poisoned");
    if idle.len() < pool.warm_slots {
        match Worker::spawn(pool.script_timeout) {
            Ok(worker) => idle.push(worker),
            Err(error) => tracing::warn!(%error, "unable to replenish the isolate pool"),
        }
    }
}

fn gone() -> BrowserError {
    BrowserError::JavaScript("isolate worker exited".into())
}
