//! Where a Live brain step's tokens go (PLAN.md, M4 step 1): the same tiny
//! step with and without the instructions and tools. Real Gemini; run by
//! hand: cargo test -p buddy-task --test live_cost -- --ignored --nocapture

use buddy_task::action;
use buddy_task::brain::SYSTEM;

#[tokio::test]
#[ignore = "real Gemini (free tier)"]
async fn where_a_steps_tokens_go() {
    let key = buddy_win::secret::load("gemini")
        .unwrap()
        .expect("a stored key");
    let usage = std::env::temp_dir().join("buddy-live-cost-usage.json");
    let tools = action::upper_case_types(action::declarations());
    let tiny = "Goal (from the person): nothing.\n<screen>\nNo active window\n</screen>\nCall cannot with reason \"test\".";
    let cases: Vec<(&str, &str, Vec<serde_json::Value>)> = vec![
        (
            "bare: one-line instructions, one tool",
            "Call the tool you are asked to.",
            vec![tools[10].clone()],
        ),
        (
            "Buddy's instructions, one tool",
            SYSTEM,
            vec![tools[10].clone()],
        ),
        (
            "one-line instructions, all tools",
            "Call the tool you are asked to.",
            tools.clone(),
        ),
        ("Buddy's instructions, all tools", SYSTEM, tools.clone()),
    ];
    for (name, system, tools) in cases {
        let r = buddy_voice::probe_brain_step(
            "gemini-4-live",
            key.expose(),
            &usage,
            system,
            tools,
            tiny,
            None,
            "AUDIO",
            true,
            true,
        )
        .await;
        match r {
            Ok(s) => println!(
                "{name:<45} prompt {:>6} | call {:?} | after {:?}",
                s.usage
                    .as_ref()
                    .and_then(|u| u.get("promptTokenCount"))
                    .cloned()
                    .unwrap_or_default(),
                s.calls.first().map(|c| c.name.clone()),
                s.call_after
            ),
            Err(e) => println!("{name:<45} failed: {e}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
}
