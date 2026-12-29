//! The jobs that are running, and a way to stop each of them.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use tokio::sync::oneshot::{self, Receiver, Sender};

#[derive(Default)]
pub struct Running(Mutex<HashMap<i64, Sender<()>>>);

impl Running {
    fn jobs(&self) -> MutexGuard<'_, HashMap<i64, Sender<()>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on the job can be stopped; for [`Self::unless_stopped`].
    pub fn start(&self, job: i64) -> Receiver<()> {
        let (stop, stopped) = oneshot::channel();
        self.jobs().insert(job, stop);
        stopped
    }

    /// Does the work of a job. False if it was stopped, and the work dropped
    /// where it stood.
    pub async fn unless_stopped(
        &self,
        job: i64,
        stopped: Receiver<()>,
        work: impl Future<Output = ()>,
    ) -> bool {
        let finished = tokio::select! {
            () = work => true,
            _ = stopped => false,
        };
        self.jobs().remove(&job);
        finished
    }

    /// False if the job is not running any more.
    pub fn stop(&self, job: i64) -> bool {
        self.jobs().remove(&job).is_some_and(|stop| stop.send(()).is_ok())
    }
}
