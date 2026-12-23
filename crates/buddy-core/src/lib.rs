//! Platform-independent core of Buddy: configuration, shortcuts and the
//! supervisor that owns cancellation. No `unsafe` here; all Win32 lives in
//! `buddy-win`.
#![forbid(unsafe_code)]

pub mod config;
pub mod hotkey;
pub mod supervisor;

pub use config::{Config, ConfigError, LogLevel};
pub use hotkey::{Chord, ChordError, Key, Modifiers};
pub use supervisor::{StopReason, StopRecord, Supervisor};
