//! Reads the real desktop, so it is opt-in: `cargo test -p buddy-win --test live_screen -- --ignored --nocapture`.
//! Nothing is saved; it checks that capture, UI Automation and OCR work here and how fast.

use std::time::Instant;

use buddy_win::{Automation, Capturer, Reader, foreground_window, monitors};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "reads the real screen"]
async fn capture_uia_and_ocr_work_on_this_desktop() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let monitors = monitors();
    for m in &monitors {
        eprintln!(
            "monitor {} {:?} dpi {} primary {}",
            m.device, m.rect, m.dpi, m.primary
        );
    }

    let capturer = Capturer::new();
    for round in 0..3 {
        let t = Instant::now();
        let frame = capturer.monitor(&monitors[0]).await.expect("capture");
        eprintln!(
            "capture #{round}: {}x{} in {:?}",
            frame.width,
            frame.height,
            t.elapsed()
        );
        assert_eq!(
            (frame.width as i32, frame.height as i32),
            (monitors[0].rect.w, monitors[0].rect.h)
        );
        let lit = frame
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] | p[1] | p[2] != 0)
            .count();
        assert!(
            lit > frame.bgra.len() / 4 / 10,
            "frame is mostly black: {lit} lit pixels"
        );
    }

    let window = foreground_window().expect("a foreground window");
    eprintln!(
        "foreground: {:?} class {:?} process {:?} rect {:?} elevated {:?}",
        window.title, window.class, window.process, window.rect, window.elevated
    );
    let automation = Automation::new();
    for round in 0..2 {
        let t = Instant::now();
        let tree = automation
            .snapshot(window.handle)
            .await
            .expect("uia snapshot");
        let actionable = tree
            .nodes
            .iter()
            .filter(|n| n.actions.any() || n.role.is_actionable())
            .count();
        eprintln!(
            "uia #{round}: {} nodes ({actionable} actionable, truncated {}) in {:?}",
            tree.nodes.len(),
            tree.truncated,
            t.elapsed()
        );
        assert!(!tree.nodes.is_empty());
        assert!(tree.nodes[0].parent.is_none());
        assert!(
            tree.nodes
                .iter()
                .skip(1)
                .all(|n| n.parent.is_some_and(|p| (p as usize) < tree.nodes.len()))
        );
    }

    let reader = Reader::new();
    eprintln!(
        "ocr language: {}",
        reader.language().await.expect("ocr engine")
    );
    let frame = capturer.monitor(&monitors[0]).await.unwrap();
    for factor in [1, 2] {
        let t = Instant::now();
        let lines = reader
            .read(
                frame.clone(),
                buddy_win::Prep::scaled(factor, buddy_win::Filter::Nearest),
            )
            .await
            .expect("ocr");
        let words: usize = lines.iter().map(|l| l.words.len()).sum();
        eprintln!(
            "ocr x{factor}: {} lines, {words} words in {:?}",
            lines.len(),
            t.elapsed()
        );
        for l in &lines {
            assert!(
                frame.screen_rect().contains_rect(l.rect)
                    || frame.screen_rect().intersect(l.rect).is_some()
            );
        }
    }
}
