//! Counts the person's mouse and keyboard events for 15 s (kinds only).
//! cargo test --release -p buddy-see --test presence_probe -- --ignored --nocapture
#[test]
#[ignore = "watches input for 15 s"]
fn count_physical_input() {
    buddy_win::presence::start().unwrap();
    for s in 1..=15 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let (m, b, k) = buddy_win::presence::counts();
        eprintln!(
            "{s:>2} s: moves {m}, buttons/wheel {b}, keys {k}, idle {:?}",
            buddy_win::presence::idle()
        );
    }
}
