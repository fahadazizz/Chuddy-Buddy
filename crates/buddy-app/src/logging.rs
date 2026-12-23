//! Logs go to the console and to a daily file kept for 14 days. The level comes
//! from buddy.toml and can change while running, unless `BUDDY_LOG` overrides it.

use std::io::IsTerminal;
use std::path::Path;

use anyhow::Context;
use buddy_core::LogLevel;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt, reload};

const ENV_OVERRIDE: &str = "BUDDY_LOG";

#[derive(Debug)]
pub struct Logging {
    _guard: WorkerGuard,
    filter: reload::Handle<EnvFilter, Registry>,
    pinned_by_env: bool,
}

/// Buddy's own crates log at `level`; dependencies only warn.
fn filter_for(level: LogLevel) -> EnvFilter {
    let l = level.as_str();
    EnvFilter::new(format!(
        "warn,buddy={l},buddy_core={l},buddy_win={l},buddy_see={l},buddy_pixels={l},buddy_voice={l}"
    ))
}

/// What the console shows; the file always gets everything at the level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    All,
    /// For commands that print their own output: only warnings and errors.
    Warnings,
}

pub fn init(level: LogLevel, dir: &Path, console: Console) -> anyhow::Result<Logging> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("buddy")
        .filename_suffix("log")
        .max_log_files(14)
        .build(dir)
        .with_context(|| format!("opening the log in {}", dir.display()))?;
    let (file, guard) = tracing_appender::non_blocking(file);

    let env = std::env::var(ENV_OVERRIDE).ok();
    let pinned_by_env = env.is_some();
    let filter = match env {
        Some(directives) => EnvFilter::try_new(&directives)
            .with_context(|| format!("{ENV_OVERRIDE}={directives:?} is not a valid filter"))?,
        None => filter_for(level),
    };
    let (filter, handle) = reload::Layer::new(filter);
    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(std::io::stderr().is_terminal())
                .with_target(false)
                .with_filter(match console {
                    Console::All => LevelFilter::TRACE,
                    Console::Warnings => LevelFilter::WARN,
                }),
        )
        .with(fmt::layer().with_writer(file).with_ansi(false))
        .try_init()
        .context("logging was already initialised")?;
    Ok(Logging {
        _guard: guard,
        filter: handle,
        pinned_by_env,
    })
}

impl Logging {
    pub fn set_level(&self, level: LogLevel) {
        if self.pinned_by_env {
            tracing::info!("log level stays as {ENV_OVERRIDE} says; unset it to use buddy.toml");
            return;
        }
        if let Err(e) = self.filter.reload(filter_for(level)) {
            tracing::warn!("could not change the log level: {e}");
        }
    }
}
