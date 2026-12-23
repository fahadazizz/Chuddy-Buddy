//! Platform-independent core of Buddy: configuration, shortcuts, geometry,
//! control roles and the supervisor that owns cancellation. No `unsafe` here;
//! all Win32 lives in `buddy-win`.
#![forbid(unsafe_code)]

pub mod clock;
pub mod config;
pub mod geom;
pub mod hotkey;
pub mod resample;
pub mod role;
pub mod supervisor;

pub use config::{Config, ConfigError, LogLevel};
pub use geom::{Point, Rect};
pub use hotkey::{Chord, ChordError, Key, Modifiers};
pub use role::Role;
pub use supervisor::{StopReason, StopRecord, Supervisor};
