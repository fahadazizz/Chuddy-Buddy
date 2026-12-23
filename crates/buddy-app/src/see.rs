//! `buddy see`: one observation of the screen, written to a folder so a person
//! can check what Buddy sees: the screenshot, the numbered controls and the
//! text it would give a model.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use buddy_see::{Eyes, Options, marks};

pub fn see(out: &Path, delay: Duration, ocr: bool, private: &[String]) -> anyhow::Result<()> {
    anyhow::ensure!(
        buddy_win::per_monitor_v2(),
        "Buddy is not Per-Monitor-V2 DPI aware; boxes would not line up"
    );
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    if !delay.is_zero() {
        eprintln!(
            "Looking in {:.1} s; switch to the window you want to check.",
            delay.as_secs_f32()
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()?;
    let observation = runtime.block_on(async {
        tokio::time::sleep(delay).await;
        let eyes = Eyes::with_privacy(private);
        eyes.look(Options {
            ocr,
            ..Options::default()
        })
        .await
    })?;

    let screen = out.join("screen.png");
    marks::to_image(&observation.frame)
        .save(&screen)
        .with_context(|| format!("writing {}", screen.display()))?;
    let marked = out.join("marks.png");
    marks::render(
        &observation.frame,
        &observation.elements,
        observation.monitor.scale(),
    )
    .save(&marked)
    .with_context(|| format!("writing {}", marked.display()))?;
    let json = out.join("observation.json");
    std::fs::write(&json, serde_json::to_vec_pretty(&observation)?)
        .with_context(|| format!("writing {}", json.display()))?;
    let text = observation.describe();
    let txt = out.join("elements.txt");
    std::fs::write(&txt, &text).with_context(|| format!("writing {}", txt.display()))?;

    print!("{text}");
    let t = &observation.timings;
    println!(
        "\nCapture {} ms, UI Automation {} ms, OCR {} ms, total {} ms",
        t.capture_ms, t.uia_ms, t.ocr_ms, t.total_ms
    );
    println!(
        "Wrote screen.png, marks.png, observation.json and elements.txt to {}",
        out.display()
    );
    Ok(())
}
