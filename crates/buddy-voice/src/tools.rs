//! Buddy's tools as Gemini sees them: declared in setup, called by Gemini,
//! run by the agent (agent.rs), each call on its own task with its own
//! cancel. Every call is answered, whatever happens to it, except one that
//! Gemini itself cancelled. M4 adds the tools that see and operate the PC.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Notify;

pub use crate::protocol::Scheduling;

/// Whether Gemini waits for a call's answer. Always declared: on current
/// Live models a function without it is non-blocking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    /// Gemini waits for the answer before it goes on (it may be cancelled
    /// if the person speaks over it). For quick tools whose answer the
    /// reply depends on.
    Blocking,
    /// Gemini goes on talking while the tool runs; the answer is then
    /// delivered as `Scheduling` says (a stopped call's answer is always
    /// silent). For tools that take a while.
    NonBlocking(Scheduling),
}

impl Behavior {
    /// How an answer is scheduled: none for a blocking call (Gemini is
    /// waiting); silent for a stopped call, so the person isn't answered
    /// after telling Buddy to stop.
    pub fn scheduling(self, stopped: bool) -> Option<Scheduling> {
        match self {
            Behavior::Blocking => None,
            Behavior::NonBlocking(_) if stopped => Some(Scheduling::Silent),
            Behavior::NonBlocking(s) => Some(s),
        }
    }
}

/// What a tool returns: the answer Gemini gets, or why it failed.
pub type Outcome = Result<Value, String>;
pub type ToolFuture = Pin<Box<dyn Future<Output = Outcome> + Send>>;
pub type Handler = Arc<dyn Fn(Value, Cancel) -> ToolFuture + Send + Sync>;

/// Tells a running call to give up: Gemini cancelled it, it ran out of
/// time, or the person stopped Buddy.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelInner>);

#[derive(Default)]
struct CancelInner {
    set: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.set.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.set.load(Ordering::SeqCst)
    }

    /// Resolves once cancelled.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.0.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

impl std::fmt::Debug for Cancel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cancel({})", self.is_cancelled())
    }
}

/// One tool.
#[derive(Clone)]
pub struct Tool {
    pub name: String,
    /// Gemini's function declaration (name, description, parameters).
    pub declaration: Value,
    /// Longest a call may run before it is cancelled and answered with an
    /// error, so Gemini is never left waiting on a stuck tool.
    pub limit: Duration,
    pub behavior: Behavior,
    pub run: Handler,
}

impl std::fmt::Debug for Tool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.name)
            .field("limit", &self.limit)
            .field("behavior", &self.behavior)
            .finish_non_exhaustive()
    }
}

impl Tool {
    /// A blocking tool called `name`: `description` tells Gemini when to
    /// call it, `parameters` (a JSON schema object, or None) what to pass.
    pub fn new<F, Fut>(
        name: &str,
        description: &str,
        parameters: Option<Value>,
        limit: Duration,
        run: F,
    ) -> Self
    where
        F: Fn(Value, Cancel) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        let mut declaration = serde_json::json!({
            "name": name,
            "description": description,
            "behavior": "BLOCKING",
        });
        if let Some(p) = parameters {
            declaration["parameters"] = p;
        }
        Self {
            name: name.to_owned(),
            declaration,
            limit,
            behavior: Behavior::Blocking,
            run: Arc::new(move |args, cancel| Box::pin(run(args, cancel))),
        }
    }

    /// Makes the tool non-blocking, its answers delivered as `scheduling`.
    #[must_use]
    pub fn non_blocking(mut self, scheduling: Scheduling) -> Self {
        self.behavior = Behavior::NonBlocking(scheduling);
        self.declaration["behavior"] = "NON_BLOCKING".into();
        self
    }

    /// See [`Behavior::scheduling`].
    pub fn scheduling(&self, stopped: bool) -> Option<Scheduling> {
        self.behavior.scheduling(stopped)
    }
}

/// The tools Buddy offers Gemini. Cheap to clone.
#[derive(Clone, Default, Debug)]
pub struct Tools(Arc<Vec<Tool>>);

impl Tools {
    /// Err: two tools share a name (Gemini could not tell them apart).
    pub fn new(tools: Vec<Tool>) -> Result<Self, String> {
        let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        if let Some(w) = names.windows(2).find(|w| w[0] == w[1]) {
            return Err(format!("two tools are named {:?}", w[0]));
        }
        Ok(Self(Arc::new(tools)))
    }

    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.0.iter().find(|t| t.name == name)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// For [`crate::SessionConfig::tools`]: none when there are no tools.
    pub fn declarations(&self) -> Vec<Value> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let list: Vec<Value> = self.0.iter().map(|t| t.declaration.clone()).collect();
        vec![serde_json::json!({ "functionDeclarations": list })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(name: &str) -> Tool {
        Tool::new(
            name,
            "does nothing",
            None,
            Duration::from_secs(1),
            |_, _| async { Ok(Value::Null) },
        )
    }

    #[test]
    fn declarations_are_what_gemini_takes() {
        let t = Tools::new(vec![
            noop("a"),
            Tool::new(
                "b",
                "takes a number",
                Some(
                    serde_json::json!({"type": "OBJECT", "properties": {"n": {"type": "NUMBER"}}}),
                ),
                Duration::from_secs(1),
                |_, _| async { Ok(Value::Null) },
            ),
        ])
        .unwrap();
        assert_eq!(
            t.declarations(),
            [serde_json::json!({"functionDeclarations": [
                {"name": "a", "description": "does nothing", "behavior": "BLOCKING"},
                {"name": "b", "description": "takes a number", "behavior": "BLOCKING",
                 "parameters": {"type": "OBJECT", "properties": {"n": {"type": "NUMBER"}}}},
            ]})]
        );
        let slow = noop("c").non_blocking(Scheduling::WhenIdle);
        assert_eq!(slow.declaration["behavior"], "NON_BLOCKING");
        assert_eq!(slow.scheduling(false), Some(Scheduling::WhenIdle));
        assert_eq!(slow.scheduling(true), Some(Scheduling::Silent));
        assert_eq!(noop("a").scheduling(true), None);
        assert!(Tools::default().declarations().is_empty());
        assert!(t.get("b").is_some() && t.get("c").is_none());
    }

    #[test]
    fn two_tools_may_not_share_a_name() {
        let e = Tools::new(vec![noop("a"), noop("b"), noop("a")]).unwrap_err();
        assert!(e.contains("\"a\""), "{e}");
    }

    #[tokio::test]
    async fn a_cancel_wakes_whoever_waits_on_it_even_if_it_came_first() {
        let c = Cancel::default();
        let w = c.clone();
        let waiter = tokio::spawn(async move { w.cancelled().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        c.cancel();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("woken")
            .unwrap();
        // Already cancelled: returns at once.
        tokio::time::timeout(Duration::from_millis(50), c.cancelled())
            .await
            .expect("at once");
        assert!(c.is_cancelled());
    }
}
