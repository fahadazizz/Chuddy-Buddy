//! Pixel operations that must be fast in every build.
//!
//! This crate has no dependencies and a non-generic API, so its machine code
//! is generated here, with this crate's settings. The workspace compiles it
//! optimised even in debug builds (`[profile.dev.package.buddy-pixels]`):
//! unoptimised, enlarging one screen for OCR took 2.7 s instead of ~60 ms.
//! Everything else stays fully debuggable.
#![forbid(unsafe_code)]

mod resample;

pub use resample::{Filter, enlarge};
