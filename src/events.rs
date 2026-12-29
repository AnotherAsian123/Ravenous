//! In-process event broadcaster: UI updates without polling.

use serde_json::json;
use tokio::sync::broadcast;

#[derive(Clone, Debug)]
pub struct Event {
    pub name: &'static str,
    pub data: String,
}

pub struct Events(broadcast::Sender<Event>);

impl Default for Events {
    fn default() -> Self {
        Self(broadcast::channel(256).0)
    }
}

impl Events {
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.0.subscribe()
    }

    fn send(&self, name: &'static str, data: String) {
        let _ = self.0.send(Event { name, data }); // no open page is fine
    }

    /// Posts were added, removed or changed shape: pages reload the queue.
    pub fn queue(&self) {
        self.send("queue", "1".into());
    }

    /// One item changed status. Pages update that chip in place, so a long
    /// queue is not sent again for every finished file.
    pub fn media(&self, id: i64, status: &str, job: i64) {
        self.send("media", json!({"id": id, "status": status, "job": job}).to_string());
    }

    /// History changed without a job finishing.
    pub fn history(&self) {
        self.send("history", "1".into());
    }

    pub fn digest(&self) {
        self.send("digest", "1".into());
    }

    pub fn job_started(&self) {
        self.send("started", "1".into());
    }

    pub fn job(&self, job: &crate::db::Job) {
        self.send(
            "job",
            json!({
                "id": job.id, "kind": job.kind, "label": job.label,
                "status": job.status, "detail": job.detail,
            })
            .to_string(),
        );
    }
}
