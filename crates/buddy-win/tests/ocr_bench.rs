//! OCR test bench. Text is drawn off-screen with GDI, the same renderer most
//! Windows apps use, so the exact expected text of every line is known. Each
//! image goes straight to OCR: capture is tested separately (known_window.rs).
//!
//! `cargo test --release -p buddy-win --test ocr_bench -- --ignored --nocapture`
//! prints accuracy per preparation, font, size and theme, and writes every
//! misread line to `target/tmp/ocr_bench_errors.csv`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use buddy_core::Point;
use buddy_win::{Filter, Frame, OcrLine, Prep, Reader};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject, FF_DONTCARE, FONT_QUALITY, FW_NORMAL,
    FillRect, GdiFlush, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    TextOutW,
};

/// Text an assistant must not get wrong: prices, times, dates, versions,
/// paths, addresses, plus ordinary UI phrases.
pub const CORPUS: [&str; 24] = [
    "Please verify critical facts before sending",
    "Invoice 2024-0917 total $1,284.50",
    "Wi-Fi connected, secured",
    "Last saved at 10:42 AM",
    "Downloads (14 items)",
    "Open File Explorer",
    "Battery 87% - 3 hr 12 min remaining",
    "Meeting at 14:30 on 12/23/2026",
    "Order #A7X-10293 shipped",
    "Total: $19.99 + $4.01 tax = $24.00",
    "C:\\Users\\Public\\Documents\\report_v2.docx",
    "https://example.com/docs/setup?id=42",
    "support@example.com",
    "Version 1.0.13 (build 26300)",
    "Page 1 of 10",
    "CPU 26.5% Memory 251,512K",
    "Save changes to Untitled?",
    "Don't save",
    "Cancel",
    "Settings > Network & internet > Wi-Fi",
    "Temperature 21°C, feels like 19°C",
    "Phone +1 (555) 013-2477",
    "Uploading 3 of 17 files... 42%",
    "Wednesday, December 23",
];

#[derive(Debug)]
pub struct Style {
    pub font: &'static str,
    pub points: i32,
    pub fg: u32,
    pub bg: u32,
    pub quality: FONT_QUALITY,
    pub left: i32,
}

/// Draws one line of text per corpus entry. Returns the image and the top y
/// of each line.
pub fn render(lines: &[&str], s: &Style) -> (Frame, Vec<i32>) {
    let px = s.points * 96 / 72;
    let spacing = px * 2 + 6;
    let (w, h) = (1100, 20 + spacing * lines.len() as i32);
    // SAFETY: a memory DC with a top-down 32 bpp DIB; every GDI object made
    // here is deselected and deleted before returning, and `bits` is read only
    // after GdiFlush while the bitmap is alive.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old_bmp = SelectObject(dc, bmp.into());
        let brush = CreateSolidBrush(COLORREF(s.bg));
        FillRect(
            dc,
            &RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            brush,
        );
        let font = CreateFontW(
            -px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            s.quality,
            FF_DONTCARE.0 as u32,
            &windows::core::HSTRING::from(s.font),
        );
        let old_font = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(s.fg));
        let mut tops = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            let y = 10 + i as i32 * spacing;
            let text: Vec<u16> = line.encode_utf16().collect();
            let _ = TextOutW(dc, s.left, y, &text);
            tops.push(y);
        }
        let _ = GdiFlush();
        let len = (w * h * 4) as usize;
        let mut bgra = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(font.into());
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        let frame = Frame {
            width: w as u32,
            height: h as u32,
            bgra,
            origin: Point { x: 0, y: 0 },
            captured_at: Instant::now(),
        };
        (frame, tops)
    }
}

pub fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// The text OCR found for each expected line, matched by vertical position.
pub fn assign(lines: &[OcrLine], tops: &[i32], spacing: i32) -> Vec<String> {
    let mut found: Vec<Vec<&OcrLine>> = vec![Vec::new(); tops.len()];
    for l in lines {
        let c = l.rect.center().y;
        if let Some(i) = tops
            .iter()
            .position(|&t| c >= t - spacing / 4 && c < t + spacing * 3 / 4)
        {
            found[i].push(l);
        }
    }
    found
        .into_iter()
        .map(|mut v| {
            v.sort_by_key(|l| l.rect.x);
            v.iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// Tokens a person would act on: anything with a digit or a symbol.
pub fn critical(text: &str) -> Vec<&str> {
    text.split_whitespace()
        .filter(|t| {
            t.chars()
                .any(|c| c.is_ascii_digit() || "$%:/@\\#.".contains(c))
        })
        .collect()
}

#[derive(Debug, Default, Clone)]
pub struct Score {
    pub chars: usize,
    pub errors: usize,
    pub lines: usize,
    pub exact: usize,
    pub tokens: usize,
    pub tokens_right: usize,
    pub time: Duration,
}

impl Score {
    pub fn add(&mut self, truth: &str, read: &str) {
        let e = edit_distance(read, truth);
        self.chars += truth.chars().count();
        self.errors += e;
        self.lines += 1;
        self.exact += usize::from(e == 0);
        let got: Vec<&str> = read.split_whitespace().collect();
        for t in critical(truth) {
            self.tokens += 1;
            self.tokens_right += usize::from(got.contains(&t));
        }
    }
    pub fn merge(&mut self, o: &Score) {
        self.chars += o.chars;
        self.errors += o.errors;
        self.lines += o.lines;
        self.exact += o.exact;
        self.tokens += o.tokens;
        self.tokens_right += o.tokens_right;
        self.time += o.time;
    }
    pub fn row(&self) -> String {
        format!(
            "chars {:>5.1}%  lines exact {:>5.1}%  numbers/symbols exact {:>5.1}%  {:>6.0} ms/image",
            100.0 * (1.0 - self.errors as f64 / self.chars.max(1) as f64),
            100.0 * self.exact as f64 / self.lines.max(1) as f64,
            100.0 * self.tokens_right as f64 / self.tokens.max(1) as f64,
            self.time.as_secs_f64() * 1000.0 / (self.lines / CORPUS.len()).max(1) as f64,
        )
    }
}

/// Floors for `screen_preparation_keeps_its_measured_accuracy`: the levels
/// measured on its sample when `Prep::SCREEN` was chosen, less one point.
/// Measured 98.6 % and 85.6 % (raw capture: 93.7 % and 78.4 %).
const SCREEN_MIN_CHARS: f64 = 97.6;
const SCREEN_MIN_TOKENS: f64 = 84.6;

pub const FONTS: [&str; 5] = [
    "Segoe UI",
    "Segoe UI Variable Text",
    "Consolas",
    "Arial",
    "Calibri",
];
pub const SIZES: [i32; 6] = [8, 9, 10, 11, 12, 14];
/// (name, text colour, background), COLORREF is 0x00BBGGRR.
pub const THEMES: [(&str, u32, u32); 2] = [
    ("light", 0x0020_2020, 0x00F3_F3F3),
    ("dark", 0x00FF_FFFF, 0x0020_2020),
];

#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark: several minutes in debug; run with --release"]
async fn ocr_accuracy_by_preparation() {
    let preps: [(&str, Prep); 9] = [
        ("1x raw", Prep::RAW),
        (
            "1x gray",
            Prep {
                gray: true,
                ..Prep::RAW
            },
        ),
        ("2x nearest", Prep::scaled(2, Filter::Nearest)),
        ("2x bilinear", Prep::scaled(2, Filter::Bilinear)),
        ("2x catmull-rom", Prep::scaled(2, Filter::CatmullRom)),
        ("2x lanczos3", Prep::scaled(2, Filter::Lanczos3)),
        ("3x bilinear", Prep::scaled(3, Filter::Bilinear)),
        ("3x catmull-rom", Prep::scaled(3, Filter::CatmullRom)),
        ("3x lanczos3", Prep::scaled(3, Filter::Lanczos3)),
    ];
    let reader = Reader::new();
    let mut total: BTreeMap<&str, Score> = BTreeMap::new();
    let mut by_size: BTreeMap<(&str, i32), Score> = BTreeMap::new();
    let mut by_font: BTreeMap<(&str, &str), Score> = BTreeMap::new();
    let mut by_theme: BTreeMap<(&str, &str), Score> = BTreeMap::new();
    let mut errors = String::from("prep,font,points,theme,quality,truth,read\n");
    for quality in [CLEARTYPE_QUALITY, ANTIALIASED_QUALITY] {
        let qname = if quality == CLEARTYPE_QUALITY {
            "cleartype"
        } else {
            "grayscale"
        };
        for font in FONTS {
            for points in SIZES {
                for (theme, fg, bg) in THEMES {
                    // Grayscale smoothing is checked on the default font only.
                    if quality == ANTIALIASED_QUALITY && font != "Segoe UI" {
                        continue;
                    }
                    let style = Style {
                        font,
                        points,
                        fg,
                        bg,
                        quality,
                        left: 20,
                    };
                    let (frame, tops) = render(&CORPUS, &style);
                    let spacing = points * 96 / 72 * 2 + 6;
                    for (name, prep) in preps {
                        let t = Instant::now();
                        let lines = reader.read(frame.clone(), prep).await.unwrap();
                        let mut score = Score {
                            time: t.elapsed(),
                            ..Score::default()
                        };
                        for (truth, read) in CORPUS.iter().zip(assign(&lines, &tops, spacing)) {
                            score.add(truth, &read);
                            if read != *truth {
                                let _ = writeln!(
                                    errors,
                                    "{name},{font},{points},{theme},{qname},{truth:?},{read:?}"
                                );
                            }
                        }
                        if quality == CLEARTYPE_QUALITY {
                            total.entry(name).or_default().merge(&score);
                            by_size.entry((name, points)).or_default().merge(&score);
                            by_font.entry((name, font)).or_default().merge(&score);
                            by_theme.entry((name, theme)).or_default().merge(&score);
                        } else {
                            total
                                .entry(if name == "1x raw" {
                                    "1x raw, grayscale AA"
                                } else {
                                    ""
                                })
                                .or_default()
                                .merge(&score);
                        }
                    }
                }
            }
        }
    }
    total.remove("");
    eprintln!(
        "\n== All ClearType images ({} fonts x {} sizes x {} themes x {} lines) ==",
        FONTS.len(),
        SIZES.len(),
        THEMES.len(),
        CORPUS.len()
    );
    for (name, _) in preps {
        eprintln!("{name:<16} {}", total[name].row());
    }
    eprintln!(
        "{:<16} {}",
        "1x raw, gray AA",
        total["1x raw, grayscale AA"].row()
    );
    for focus in ["1x raw", "2x bilinear", "3x catmull-rom"] {
        eprintln!("\n== {focus}: by size ==");
        for p in SIZES {
            eprintln!("{p:>2} pt  {}", by_size[&(focus, p)].row());
        }
        eprintln!("== {focus}: by font ==");
        for f in FONTS {
            eprintln!("{f:<24} {}", by_font[&(focus, f)].row());
        }
        eprintln!("== {focus}: by theme ==");
        for (t, ..) in THEMES {
            eprintln!("{t:<6} {}", by_theme[&(focus, t)].row());
        }
    }
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("ocr_bench_errors.csv");
    std::fs::write(&path, errors).unwrap();
    eprintln!("\nmisread lines: {}", path.display());
}

/// Joins a line's words, dropping the space between two words whose gap is
/// under `k` x the line's height (OCR often splits "10:42" into "1 0:42").
pub fn join_words(line: &OcrLine, k: f32) -> String {
    if k <= 0.0 || line.words.len() < 2 {
        return line.text.clone();
    }
    let mut heights: Vec<i32> = line.words.iter().map(|w| w.rect.h).collect();
    heights.sort();
    let h = heights[heights.len() / 2] as f32;
    let mut out = line.words[0].text.clone();
    for pair in line.words.windows(2) {
        let gap = (pair[1].rect.x - pair[0].rect.right()) as f32;
        if gap >= k * h {
            out.push(' ');
        }
        out.push_str(&pair[1].text);
    }
    out
}

/// Pass 1 finds lines in the whole image; pass 2 re-reads each line alone,
/// cropped with a margin and enlarged. Returns the re-read lines.
pub async fn two_pass(
    reader: &Reader,
    frame: &Frame,
    first: Prep,
    zoom: Option<Prep>,
) -> Vec<OcrLine> {
    let lines = reader.read(frame.clone(), first).await.unwrap();
    let Some(zoom) = zoom else { return lines };
    let mut out = Vec::new();
    for l in lines {
        let (px, py) = (l.rect.h, l.rect.h / 2 + 2);
        let area = buddy_core::Rect::new(
            l.rect.x - px,
            l.rect.y - py,
            l.rect.w + 2 * px,
            l.rect.h + 2 * py,
        );
        let Some(crop) = frame.crop(area) else {
            continue;
        };
        let mut sub = reader.read(crop, zoom).await.unwrap();
        // Keep only text on this line, not slivers of the lines above/below.
        sub.retain(|s| l.rect.contains(s.rect.center()) || s.rect.contains(l.rect.center()));
        if sub.is_empty() {
            out.push(l);
            continue;
        }
        sub.sort_by_key(|s| s.rect.x);
        let words: Vec<_> = sub.iter().flat_map(|s| s.words.clone()).collect();
        let text = sub
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(OcrLine {
            text,
            rect: l.rect,
            words,
        });
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark: run with --release"]
async fn ocr_two_pass_and_word_joining() {
    let plans: [(&str, Prep, Option<Prep>); 5] = [
        ("1x only", Prep::RAW, None),
        ("3x catmull only", Prep::scaled(3, Filter::CatmullRom), None),
        (
            "1x + lines 3x catmull",
            Prep::RAW,
            Some(Prep::scaled(3, Filter::CatmullRom)),
        ),
        (
            "1x + lines 4x catmull",
            Prep::RAW,
            Some(Prep::scaled(4, Filter::CatmullRom)),
        ),
        (
            "2x bilin + lines 4x catmull",
            Prep::scaled(2, Filter::Bilinear),
            Some(Prep::scaled(4, Filter::CatmullRom)),
        ),
    ];
    let ks = [0.0f32, 0.1, 0.15, 0.2, 0.25, 0.3];
    // Tune the word gap on three fonts, check it on the other two.
    let tune = ["Segoe UI", "Arial", "Calibri"];
    let reader = Reader::new();
    let mut scores: BTreeMap<(usize, usize, bool), Score> = BTreeMap::new();
    let mut by_size: BTreeMap<(usize, i32), Score> = BTreeMap::new();
    for font in FONTS {
        for points in SIZES {
            for (_, fg, bg) in THEMES {
                let style = Style {
                    font,
                    points,
                    fg,
                    bg,
                    quality: CLEARTYPE_QUALITY,
                    left: 20,
                };
                let (frame, tops) = render(&CORPUS, &style);
                let spacing = points * 96 / 72 * 2 + 6;
                for (p, (_, first, zoom)) in plans.iter().enumerate() {
                    let t = Instant::now();
                    let lines = two_pass(&reader, &frame, *first, *zoom).await;
                    let time = t.elapsed();
                    for (ki, &k) in ks.iter().enumerate() {
                        let joined: Vec<OcrLine> = lines
                            .iter()
                            .map(|l| OcrLine {
                                text: join_words(l, k),
                                ..l.clone()
                            })
                            .collect();
                        let mut s = Score {
                            time: if ki == 0 { time } else { Duration::ZERO },
                            ..Score::default()
                        };
                        for (truth, read) in CORPUS.iter().zip(assign(&joined, &tops, spacing)) {
                            s.add(truth, &read);
                        }
                        scores
                            .entry((p, ki, tune.contains(&font)))
                            .or_default()
                            .merge(&s);
                        if ki == 0 {
                            by_size.entry((p, points)).or_default().merge(&s);
                        }
                    }
                }
            }
        }
    }
    for (p, (name, ..)) in plans.iter().enumerate() {
        eprintln!("\n== {name} ==");
        for (ki, k) in ks.iter().enumerate() {
            let mut all = scores[&(p, ki, true)].clone();
            all.merge(&scores[&(p, ki, false)]);
            let mut held = scores[&(p, ki, false)].clone();
            if ki != 0 {
                all.time = scores[&(p, 0, true)].time + scores[&(p, 0, false)].time;
                held.time = scores[&(p, 0, false)].time;
            }
            eprintln!("join<{k:.2}h  tune+check: {}", all.row());
            eprintln!("            check only: {}", held.row());
        }
        for pt in SIZES {
            eprintln!("  {pt:>2} pt  {}", by_size[&(p, pt)].row());
        }
    }
}

/// Can two independent reads tell right numbers from wrong ones? A number or
/// symbol token in the main read counts as "confirmed" when the check read has
/// the same token on the same line. Prints how often confirmed tokens are right
/// (precision) and how many of all true tokens end up confirmed (coverage).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark: run with --release"]
async fn ocr_agreement_as_confidence() {
    let pairs: [(&str, Prep, Prep); 4] = [
        (
            "2x catmull, checked by 1x",
            Prep::scaled(2, Filter::CatmullRom),
            Prep::RAW,
        ),
        (
            "2x catmull, checked by 3x lanczos",
            Prep::scaled(2, Filter::CatmullRom),
            Prep::scaled(3, Filter::Lanczos3),
        ),
        (
            "2x catmull, checked by 2x bilinear gray",
            Prep::scaled(2, Filter::CatmullRom),
            Prep {
                gray: true,
                ..Prep::scaled(2, Filter::Bilinear)
            },
        ),
        (
            "3x catmull, checked by 2x lanczos",
            Prep::scaled(3, Filter::CatmullRom),
            Prep::scaled(2, Filter::Lanczos3),
        ),
    ];
    let reader = Reader::new();
    // (pair) -> [main tokens, main right, confirmed, confirmed right, truth tokens]
    let mut stats = vec![[0usize; 5]; pairs.len()];
    let mut wrong_but_confirmed: Vec<Vec<String>> = vec![Vec::new(); pairs.len()];
    let mut times = vec![Duration::ZERO; pairs.len()];
    for font in FONTS {
        for points in SIZES {
            for (_, fg, bg) in THEMES {
                let style = Style {
                    font,
                    points,
                    fg,
                    bg,
                    quality: CLEARTYPE_QUALITY,
                    left: 20,
                };
                let (frame, tops) = render(&CORPUS, &style);
                let spacing = points * 96 / 72 * 2 + 6;
                for (p, (_, main, check)) in pairs.iter().enumerate() {
                    let t = Instant::now();
                    let (a, b) = tokio::join!(reader.read(frame.clone(), *main), async {
                        // Same worker thread: the reads run one after the other.
                        reader.read(frame.clone(), *check).await
                    });
                    times[p] += t.elapsed();
                    let (a, b) = (
                        assign(&a.unwrap(), &tops, spacing),
                        assign(&b.unwrap(), &tops, spacing),
                    );
                    for ((truth, ra), rb) in CORPUS.iter().zip(&a).zip(&b) {
                        let truth_tokens = critical(truth);
                        let s = &mut stats[p];
                        s[4] += truth_tokens.len();
                        let other: Vec<&str> = rb.split_whitespace().collect();
                        for tok in critical(ra) {
                            let right = truth_tokens.contains(&tok);
                            s[0] += 1;
                            s[1] += usize::from(right);
                            if other.contains(&tok) {
                                s[2] += 1;
                                s[3] += usize::from(right);
                                if !right {
                                    wrong_but_confirmed[p]
                                        .push(format!("{tok:?} in {truth:?} ({font} {points}pt)"));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for (p, (name, ..)) in pairs.iter().enumerate() {
        let [n, right, conf, conf_right, truth] = stats[p];
        eprintln!(
            "{name:<40} main read right {:>5.1}% | confirmed right {:>5.2}% ({conf_right}/{conf}) | true tokens confirmed {:>5.1}% | {:>4.0} ms/image",
            100.0 * right as f64 / n as f64,
            100.0 * conf_right as f64 / conf.max(1) as f64,
            100.0 * conf_right as f64 / truth as f64,
            times[p].as_secs_f64() * 1000.0 / 60.0,
        );
        for w in wrong_but_confirmed[p].iter().take(8) {
            eprintln!("    wrong yet confirmed: {w}");
        }
    }
}

/// Writes sample bench images to target/tmp so a person can check that the
/// text is drawn as intended (glyphs, smoothing, themes).
#[test]
#[ignore = "writes images for inspection"]
fn save_sample_images() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    for (name, font, points, (_, fg, bg)) in [
        ("segoe9_light", "Segoe UI", 9, THEMES[0]),
        ("segoe9_dark", "Segoe UI", 9, THEMES[1]),
        ("consolas8_light", "Consolas", 8, THEMES[0]),
    ] {
        let (frame, _) = render(
            &CORPUS,
            &Style {
                font,
                points,
                fg,
                bg,
                quality: CLEARTYPE_QUALITY,
                left: 20,
            },
        );
        let mut rgba = frame.bgra.clone();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let img = image::RgbaImage::from_raw(frame.width, frame.height, rgba).unwrap();
        img.save(dir.join(format!("bench_{name}.png"))).unwrap();
    }
}

/// Text that starts right at a contrasting edge (a coloured cell or badge
/// border): how close can the edge be before the first letter is lost?
#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark"]
async fn ocr_text_next_to_an_edge() {
    let reader = Reader::new();
    let lines = [
        "Wi-Fi connected, secured",
        "Battery 87% remaining",
        "Total $24.00",
        "Version 1.0.13",
    ];
    for prep in [Prep::RAW, Prep::scaled(2, Filter::CatmullRom)] {
        for margin in [0, 1, 2, 4, 8] {
            let mut first_lost = 0;
            let mut total = 0;
            for (font, points) in [
                ("Segoe UI", 9),
                ("Segoe UI", 12),
                ("Arial", 10),
                ("Calibri", 11),
            ] {
                let left = 30;
                let (mut frame, tops) = render(
                    &lines,
                    &Style {
                        font,
                        points,
                        fg: 0x0020_2020,
                        bg: 0x00F3_F3F3,
                        quality: CLEARTYPE_QUALITY,
                        left,
                    },
                );
                // Magenta up to `margin` px before the text, like a control edge.
                let w = frame.width as usize;
                for (i, px) in frame.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    if ((i % w) as i32) < left - margin {
                        *px = [255, 0, 255, 255];
                    }
                }
                let spacing = points * 96 / 72 * 2 + 6;
                let read = assign(&reader.read(frame, prep).await.unwrap(), &tops, spacing);
                for (truth, got) in lines.iter().zip(&read) {
                    total += 1;
                    let first = truth.split_whitespace().next().unwrap();
                    if !got.contains(first) {
                        first_lost += 1;
                        eprintln!(
                            "    {prep:?} margin {margin}: {truth:?} read as {got:?} ({font} {points}pt)"
                        );
                    }
                }
            }
            eprintln!(
                "scale {} margin {margin} px: first word wrong in {first_lost}/{total}",
                prep.scale
            );
        }
    }
}

/// Regression guard, run on every `cargo test`: on a fixed sample of fonts,
/// sizes and themes, the screen preparation must clearly beat the raw capture
/// and stay at the level measured when it was chosen (see `Prep::SCREEN`).
#[tokio::test(flavor = "multi_thread")]
async fn screen_preparation_keeps_its_measured_accuracy() {
    let sample = [
        ("Segoe UI", 9),
        ("Segoe UI Variable Text", 10),
        ("Calibri", 11),
        ("Segoe UI", 12),
    ];
    let reader = Reader::new();
    let (mut raw, mut screen) = (Score::default(), Score::default());
    for (font, points) in sample {
        for (_, fg, bg) in THEMES {
            let (frame, tops) = render(
                &CORPUS,
                &Style {
                    font,
                    points,
                    fg,
                    bg,
                    quality: CLEARTYPE_QUALITY,
                    left: 20,
                },
            );
            let spacing = points * 96 / 72 * 2 + 6;
            for (prep, score) in [(Prep::RAW, &mut raw), (Prep::SCREEN, &mut screen)] {
                let t = Instant::now();
                let lines = reader.read(frame.clone(), prep).await.unwrap();
                score.time += t.elapsed();
                for (truth, read) in CORPUS.iter().zip(assign(&lines, &tops, spacing)) {
                    score.add(truth, &read);
                }
            }
        }
    }
    let pct = |a: usize, b: usize| 100.0 * a as f64 / b as f64;
    let (raw_chars, raw_tokens) = (
        100.0 - pct(raw.errors, raw.chars),
        pct(raw.tokens_right, raw.tokens),
    );
    let (chars, tokens) = (
        100.0 - pct(screen.errors, screen.chars),
        pct(screen.tokens_right, screen.tokens),
    );
    eprintln!("raw:    {}", raw.row());
    eprintln!("screen: {}", screen.row());
    assert!(
        chars > raw_chars && tokens > raw_tokens,
        "Prep::SCREEN no longer beats the raw capture"
    );
    assert!(
        chars >= SCREEN_MIN_CHARS,
        "characters {chars:.1} % < {SCREEN_MIN_CHARS} %"
    );
    assert!(
        tokens >= SCREEN_MIN_TOKENS,
        "numbers/symbols {tokens:.1} % < {SCREEN_MIN_TOKENS} %"
    );
}
