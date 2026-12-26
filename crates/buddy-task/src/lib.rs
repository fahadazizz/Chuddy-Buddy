//! Buddy's task engine (PLAN.md, M4): a goal in, verified actions on the PC,
//! an honest report out. One step at a time: look, the brain picks one
//! action, the hands do it and check it, repeat. The rules that must hold
//! whatever the brain says (consent, never typing secrets, stop, limits,
//! "done" backed by the screen) are enforced here, in code, not in a prompt.

pub mod action;
pub mod brain;
pub mod brains;
pub mod command;
pub mod consent;
pub mod engine;
pub mod learning;
pub mod mind;
pub mod real;
pub mod safety;
pub mod world;

pub use action::{Action, Call, ExpectSpec};
pub use brain::{Brain, BrainError, CheckRequest, StepAnswer, StepRequest, Thought, Verdict};
pub use engine::{End, Limits, Person, StepLog, TaskReport, run};
pub use mind::{MindLimits, run_mind};
pub use world::{Control, Performed, View, World};

use std::future::Future;
use std::pin::Pin;

/// A boxed future, so the traits here can be used as `dyn`.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
