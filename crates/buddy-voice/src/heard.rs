//! What the person said, as the speech service transcribed it: kept apart
//! from the voice model, so a yes the model reports can be checked against
//! the person's own words (a model that mishears, or is swayed by text on
//! screen, can't give consent for them).

use std::sync::Mutex;

/// The most text kept; older speech is dropped.
const KEEP: usize = 8192;

struct Log {
    /// Characters ever noted.
    total: usize,
    /// The newest characters, ending at `total`.
    text: String,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    total: 0,
    text: String::new(),
});

/// Notes transcribed speech of the person.
pub fn note(said: &str) {
    let mut l = LOG.lock().unwrap_or_else(|p| p.into_inner());
    l.total += said.chars().count();
    l.text.push_str(said);
    let n = l.text.chars().count();
    if n > KEEP {
        let cut = l.text.char_indices().nth(n - KEEP).map_or(0, |(i, _)| i);
        l.text.drain(..cut);
    }
}

/// A point in the person's speech, to read what they say after it.
pub fn mark() -> usize {
    LOG.lock().unwrap_or_else(|p| p.into_inner()).total
}

/// What the person said after `mark` (what is still kept of it).
pub fn since(mark: usize) -> String {
    let l = LOG.lock().unwrap_or_else(|p| p.into_inner());
    let new = l.total.saturating_sub(mark);
    let kept = l.text.chars().count();
    l.text.chars().skip(kept.saturating_sub(new)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_speech_after_the_mark_is_read() {
        note("the old words ");
        let m = mark();
        assert_eq!(since(m), "");
        note("yes ");
        note("go ahead");
        assert_eq!(since(m), "yes go ahead");
        let long: String = "a".repeat(KEEP + 10);
        let m2 = mark();
        note(&long);
        assert_eq!(since(m2).chars().count(), KEEP);
    }
}
