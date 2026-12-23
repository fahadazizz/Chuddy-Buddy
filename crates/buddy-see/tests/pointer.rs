//! Pointer and touch acceptance: every gesture on real apps, judged against
//! ground truth Buddy's verdict does not see: a Brave page whose own script
//! records each event (button, click count, modifiers, hold time, drops,
//! selection, slider, scroll, zoom, drawn ink, touch fingers, pinch, turn),
//! the disk and Explorer's own selection for Explorer, the window's real
//! rectangle for moving and resizing, Calculator's arithmetic.
//!
//! After every gesture the lease rules are checked from outside: no mouse
//! button or modifier key left held, and the cursor back where it was
//! (unless the person took over: then it stays theirs).
//!
//! Opt-in: it opens apps and moves the real cursor. Hands off the mouse and
//! keyboard while it runs (Buddy yields to you, which shows as "yielded").
//!
//! cargo test --release -p buddy-see --test pointer -- --ignored --nocapture --test-threads=1

use std::path::Path;
use std::time::{Duration, Instant};

use buddy_core::{Modifiers, Point};
use buddy_see::hands::{Expect, Gesture, Report, Target, TouchGesture};
use buddy_see::{Eyes, Observation};
use buddy_win::pointer::Button;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, SetCursorPos};

mod common;
mod support;
use common::{bring_to_front, close, top_windows, wait_for};
use support::*;

const NONE: Modifiers = Modifiers::NONE;

/// Mouse buttons and modifier keys that are down right now.
fn held() -> Vec<&'static str> {
    [
        (0x01, "left"),
        (0x02, "right"),
        (0x04, "middle"),
        (0x05, "back"),
        (0x06, "forward"),
        (0x10, "shift"),
        (0x11, "ctrl"),
        (0x12, "alt"),
    ]
    .into_iter()
    // SAFETY: plain query.
    .filter(|&(vk, _)| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0)
    .map(|(_, n)| n)
    .collect()
}

fn cursor() -> Point {
    let mut p = POINT::default();
    // SAFETY: plain query.
    let _ = unsafe { GetCursorPos(&mut p) };
    Point { x: p.x, y: p.y }
}

fn put_cursor(p: Point) {
    // SAFETY: moves the cursor; not input (no hook sees it).
    let _ = unsafe { SetCursorPos(p.x, p.y) };
}

fn window_rect(hwnd: isize) -> RECT {
    let mut r = RECT::default();
    // SAFETY: plain query.
    let _ = unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) };
    r
}

/// Checks the lease rules after a gesture: nothing held, and the cursor
/// back `home` unless `took_over`.
struct Rules {
    broken: Vec<String>,
    checked: usize,
    /// System tick when the current gesture began.
    since: u64,
}

impl Rules {
    /// Call right before a gesture.
    fn start(&mut self) {
        self.since = buddy_win::presence::now();
    }

    fn check(&mut self, action: &str, home: Point, took_over: bool) {
        // The person touched the mouse or keyboard: the cursor is theirs.
        let took_over = took_over || buddy_win::presence::active_since(self.since);
        self.checked += 1;
        let h = held();
        if !h.is_empty() {
            self.broken.push(format!("{action}: still held {h:?}"));
            eprintln!("    ! still held {h:?}");
        }
        let at = cursor();
        if !took_over && at != home {
            self.broken.push(format!(
                "{action}: cursor at ({}, {}), not back at ({}, {})",
                at.x, at.y, home.x, home.y
            ));
            eprintln!("    ! cursor not restored");
        }
    }
}

fn id(obs: &Observation, name: &str) -> u32 {
    find(obs, name).unwrap_or_else(|| {
        let names: Vec<&str> = obs.elements.iter().map(|e| e.name.as_str()).collect();
        panic!("no control named {name:?}; the look has {names:?}")
    })
}

fn num(map: &std::collections::HashMap<String, String>, k: &str) -> i64 {
    map.get(k).and_then(|v| v.parse().ok()).unwrap_or(-1)
}

// --------------------------------------------------------------------- Brave

const LAB: &str = r##"<!doctype html><meta charset=utf-8><title>Pointer lab</title>
<style>
body{font:14px sans-serif;margin:8px} button{margin:2px}
#wrap{position:relative;display:inline-block}
#menu{display:none;position:absolute;left:0;top:100%;background:#eee;border:1px solid #888;padding:2px;z-index:5;white-space:nowrap}
#morew{position:relative;display:inline-block}
#sub{display:none;position:absolute;left:100%;top:0;background:#ddd;border:1px solid #888;padding:2px}
#touch{touch-action:none;width:380px;height:150px;background:#def;display:inline-block}
canvas{border:1px solid #888;touch-action:none;vertical-align:top}
</style>
<p id=state>STATE</p>
<button id=pad>Click pad</button> <button id=hold>Hold pad</button>
<span id=wrap><button id=hov>Hover menu</button><span id=menu><button id=m1>Menu first</button><br><span id=morew><button id=more>More items</button><span id=sub><button id=deep>Deep item</button></span></span></span></span>
<a href="#" id=src draggable=true>Drag source</a> <button id=dst>Drop zone</button> <a href="two.html">Go to page two</a><br><br><br>
<textarea id=ta aria-label="Text box" rows=2 cols=36>alpha beta gamma delta epsilon</textarea>
<input type=range id=vol aria-label="Volume" min=0 max=100 value=10 style="width:300px"><br>
<textarea id=sc aria-label="Scroll box" rows=4 cols=34 wrap=off></textarea>
<canvas id=draw aria-label="Drawing canvas" role=img tabindex=0 width=300 height=110></canvas>
<div id=touch role=button aria-label="Touch pad">Touch pad</div>
<script>
const S={pd:0,pb:'none',px:0,pm:'-',hold:0,hv:0,deep:0,drop:0,dfx:'none',tsel:'',vol:10,sy:0,sx:0,dpr:0,ink:0,strokes:0,dtype:'none',tt:'none',tn:0,taps:0,tlong:0,tdx:0,tpinch:0,trot:0};
function show(){let s='STATE';for(const k in S){const v=S[k];s+=' '+k+'='+(k=='tsel'?'['+v+']':v);}document.getElementById('state').textContent=s;}
const $=id=>document.getElementById(id);
const mods=e=>((e.ctrlKey?'c':'')+(e.shiftKey?'s':'')+(e.altKey?'a':''))||'-';
$('pad').addEventListener('mousedown',e=>{if(e.button==1)e.preventDefault();S.pd++;S.px=0;show();});
$('pad').addEventListener('mouseup',e=>{if(e.button>=3)e.preventDefault();S.pb=e.button;S.px=Math.max(S.px,e.detail);S.pm=mods(e);show();});
$('pad').addEventListener('contextmenu',e=>e.preventDefault());
let hd=0;$('hold').addEventListener('mousedown',()=>{hd=performance.now();});
$('hold').addEventListener('mouseup',()=>{S.hold=Math.round(performance.now()-hd);show();});
$('wrap').addEventListener('mouseenter',()=>{$('menu').style.display='block';S.hv++;show();});
$('wrap').addEventListener('mouseleave',()=>{$('menu').style.display='none';$('sub').style.display='none';});
$('morew').addEventListener('mouseenter',()=>{$('sub').style.display='block';});
$('morew').addEventListener('mouseleave',()=>{$('sub').style.display='none';});
$('deep').addEventListener('click',()=>{S.deep++;show();});
$('src').addEventListener('click',e=>e.preventDefault());
$('src').addEventListener('dragstart',e=>{e.dataTransfer.setData('text/plain','x');e.dataTransfer.effectAllowed='copyMove';});
$('dst').addEventListener('dragover',e=>{e.preventDefault();e.dataTransfer.dropEffect=e.ctrlKey?'copy':'move';});
$('dst').addEventListener('drop',e=>{e.preventDefault();S.drop++;S.dfx=e.ctrlKey?'copy':'move';$('dst').textContent='Dropped '+S.drop;show();});
document.addEventListener('selectionchange',()=>{const t=$('ta');if(document.activeElement===t){S.tsel=t.value.substring(t.selectionStart,t.selectionEnd);show();}});
$('vol').addEventListener('input',e=>{S.vol=+e.target.value;show();});
let lines='';for(let i=0;i<60;i++)lines+='line '+i+' '+'wide '.repeat(30)+'\n';$('sc').value=lines;
$('sc').addEventListener('scroll',e=>{S.sy=Math.round(e.target.scrollTop);S.sx=Math.round(e.target.scrollLeft);show();});
function zoom(){S.dpr=Math.round(devicePixelRatio*100);show();}addEventListener('resize',zoom);
const cv=$('draw'),cx=cv.getContext('2d');let drawing=false;
cv.addEventListener('pointerdown',e=>{drawing=true;cv.setPointerCapture(e.pointerId);cx.lineWidth=4;cx.beginPath();cx.moveTo(e.offsetX,e.offsetY);S.dtype=e.pointerType;});
cv.addEventListener('pointermove',e=>{if(!drawing)return;cx.lineTo(e.offsetX,e.offsetY);cx.stroke();});
cv.addEventListener('pointerup',()=>{if(!drawing)return;drawing=false;S.strokes++;const d=cx.getImageData(0,0,cv.width,cv.height).data;let n=0;for(let i=3;i<d.length;i+=4)if(d[i])n++;S.ink=n;show();});
const tp=$('touch'),P=new Map();let first=null,t0=0,max=0;
const two=()=>{const v=[...P.values()];return v.length>=2?v:null;};
let d0=0,a0=0;
tp.addEventListener('pointerdown',e=>{tp.setPointerCapture(e.pointerId);S.tt=e.pointerType;P.set(e.pointerId,{x:e.clientX,y:e.clientY});if(P.size==1){first={x:e.clientX,y:e.clientY};t0=performance.now();max=1;}max=Math.max(max,P.size);const v=two();if(v){d0=Math.hypot(v[1].x-v[0].x,v[1].y-v[0].y);a0=Math.atan2(v[1].y-v[0].y,v[1].x-v[0].x);}e.preventDefault();});
tp.addEventListener('pointermove',e=>{if(!P.has(e.pointerId))return;const v0=two();P.set(e.pointerId,{x:e.clientX,y:e.clientY});const v=two();if(v&&v0){S.tpinch=Math.round(Math.hypot(v[1].x-v[0].x,v[1].y-v[0].y)/d0*100);let a=(Math.atan2(v[1].y-v[0].y,v[1].x-v[0].x)-a0)*180/Math.PI;if(a>180)a-=360;if(a<-180)a+=360;S.trot=Math.round(a);}});
function lift(e){if(!P.has(e.pointerId))return;const p=P.get(e.pointerId);P.delete(e.pointerId);if(P.size==0){S.tn=max;if(max==1){const dt=performance.now()-t0,dx=p.x-first.x;S.tdx=Math.round(dx);if(dt<300&&Math.abs(dx)<10)S.taps++;else if(Math.abs(dx)<10)S.tlong=Math.round(dt);}show();}}
tp.addEventListener('pointerup',lift);tp.addEventListener('pointercancel',lift);
zoom();show();
</script>"##;

const TWO: &str = r##"<!doctype html><meta charset=utf-8><title>Page two</title>
<body style="font:15px sans-serif;margin:16px"><h1>Page two</h1><p>Second page.</p>"##;

async fn brave_lab(work: &Path) -> (std::process::Child, common::Top) {
    std::fs::create_dir_all(work).unwrap();
    std::fs::write(work.join("lab.html"), LAB).unwrap();
    std::fs::write(work.join("two.html"), TWO).unwrap();
    let child = std::process::Command::new(BRAVE)
        .arg(format!(
            "--user-data-dir={}",
            work.join("profile").display()
        ))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
            "--window-position=10,10",
            "--window-size=1050,700",
        ])
        .arg(work.join("lab.html"))
        .spawn()
        .unwrap();
    let pid = child.id();
    let w = wait_for("Brave", |w| {
        w.pid == pid && w.title.starts_with("Pointer lab")
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    (child, w)
}

struct Lab<'a> {
    eyes: &'a Eyes,
    t: Tally,
    rules: Rules,
    home: Point,
}

impl Lab<'_> {
    async fn look(&self) -> Observation {
        // Chromium may need a moment to expose a page it just changed.
        let mut obs = self.eyes.look(opts()).await.unwrap();
        for n in 1..=25 {
            if obs.app_texts.iter().any(|t| t.text.starts_with("STATE")) {
                if n > 1 {
                    eprintln!("    (the page showed after {n} looks)");
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            obs = self.eyes.look(opts()).await.unwrap();
        }
        obs
    }

    async fn state(&self) -> std::collections::HashMap<String, String> {
        state(&self.look().await)
    }

    /// Runs `gesture` from a fresh look with the cursor parked at home, then
    /// judges it by `truth` (given the page state before and after).
    async fn go(
        &mut self,
        action: &str,
        gesture: impl FnOnce(&Observation) -> Gesture,
        expect: impl FnOnce(&std::collections::HashMap<String, String>) -> Option<Expect>,
        truth: impl FnOnce(
            &std::collections::HashMap<String, String>,
            &std::collections::HashMap<String, String>,
        ) -> bool,
    ) -> Report {
        put_cursor(self.home);
        self.rules.start();
        let obs = self.look().await;
        let before = state(&obs);
        let expect = expect(&before);
        let r = self
            .eyes
            .pointer(&obs, gesture(&obs), expect, buddy_win::halt::Mark::now())
            .await;
        self.eyes.release_pointer().await;
        let after = self.state().await;
        let ok = truth(&before, &after);
        self.t.did(action, &r, ok);
        self.rules.check(action, self.home, false);
        r
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Brave in a throwaway profile and moves the real cursor"]
async fn brave_pointer() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if !Path::new(BRAVE).exists() {
        eprintln!("Brave not installed: skipped");
        return;
    }
    let work = std::env::temp_dir().join(format!("buddy-pointer-web-{}", std::process::id()));
    let (mut child, w) = brave_lab(&work).await;
    let eyes = Eyes::new();
    let r = window_rect(w.hwnd);
    // Off the tab strip: a tab's hover card hides the page from a look.
    put_cursor(Point {
        x: r.right - 80,
        y: r.bottom - 60,
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut lab = Lab {
        eyes: &eyes,
        t: Tally::new("pointer-brave"),
        rules: Rules {
            broken: Vec::new(),
            checked: 0,
            since: 0,
        },
        // An empty spot of the page, low right.
        home: Point {
            x: r.right - 80,
            y: r.bottom - 60,
        },
    };
    let click = |name: &'static str, button: Button, count: u32, keys: Modifiers| {
        move |o: &Observation| Gesture::Click {
            at: Target::Element(id(o, name)),
            button,
            count,
            keys,
        }
    };

    // Buttons, click counts, modifiers.
    for (label, button, n, keys, pb, px, pm) in [
        ("left click", Button::Left, 1, NONE, "0", 1, "-"),
        ("double click", Button::Left, 2, NONE, "0", 2, "-"),
        ("triple click", Button::Left, 3, NONE, "0", 3, "-"),
        ("right click", Button::Right, 1, NONE, "2", 1, "-"),
        ("middle click", Button::Middle, 1, NONE, "1", 1, "-"),
        ("back button", Button::Back, 1, NONE, "3", 1, "-"),
        ("forward button", Button::Forward, 1, NONE, "4", 1, "-"),
        ("ctrl click", Button::Left, 1, Modifiers::CTRL, "0", 1, "c"),
        (
            "shift click",
            Button::Left,
            1,
            Modifiers::SHIFT,
            "0",
            1,
            "s",
        ),
        ("alt click", Button::Left, 1, Modifiers::ALT, "0", 1, "a"),
        (
            "ctrl+shift click",
            Button::Left,
            1,
            Modifiers::CTRL | Modifiers::SHIFT,
            "0",
            1,
            "cs",
        ),
        (
            "ctrl right click",
            Button::Right,
            1,
            Modifiers::CTRL,
            "2",
            1,
            "c",
        ),
    ] {
        // The page's state line shows the click: what a caller would expect.
        let shows = move |b: &std::collections::HashMap<String, String>| {
            Some(Expect::Appears(format!(
                "pd={}",
                num(b, "pd") + i64::from(n)
            )))
        };
        lab.go(label, click("Click pad", button, n, keys), shows, |b, a| {
            num(a, "pd") == num(b, "pd") + i64::from(n)
                && a.get("pb").map(String::as_str) == Some(pb)
                && num(a, "px") == px
                && a.get("pm").map(String::as_str) == Some(pm)
        })
        .await;
    }

    // Press and hold.
    for ms in [300u32, 900] {
        lab.go(
            &format!("hold {ms} ms"),
            move |o| Gesture::Hold {
                at: Target::Element(id(o, "Hold pad")),
                button: Button::Left,
                ms,
            },
            |_| None,
            move |_, a| (i64::from(ms) - 20..=i64::from(ms) + 250).contains(&num(a, "hold")),
        )
        .await;
    }

    // Hover, then hover along a cascading menu, then click its deepest item:
    // the pointer stays parked between the gestures, as a hand would.
    put_cursor(lab.home);
    lab.rules.start();
    let obs = lab.look().await;
    let r1 = eyes
        .pointer(
            &obs,
            Gesture::Hover {
                path: vec![Target::Element(id(&obs, "Hover menu"))],
                rest_ms: 250,
            },
            Some(Expect::Appears("More items".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    let o1 = lab.look().await;
    lab.t
        .did("hover opens a menu", &r1, find(&o1, "More items").is_some());
    let r2 = eyes
        .pointer(
            &o1,
            Gesture::Hover {
                path: vec![Target::Element(id(&o1, "More items"))],
                rest_ms: 250,
            },
            Some(Expect::Appears("Deep item".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    let o2 = lab.look().await;
    lab.t.did(
        "hover opens a submenu",
        &r2,
        find(&o2, "Deep item").is_some(),
    );
    let before = state(&o2);
    let r3 = eyes
        .pointer(
            &o2,
            Gesture::click(Target::Element(id(&o2, "Deep item"))),
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    eyes.release_pointer().await;
    let after = lab.state().await;
    lab.t.did(
        "click the submenu item",
        &r3,
        num(&after, "deep") == num(&before, "deep") + 1,
    );
    lab.rules.check("hover menu sequence", lab.home, false);

    // Drag and drop, plain (move) and with Ctrl (copy).
    for (label, keys, fx) in [
        ("drag and drop", NONE, "move"),
        ("ctrl drag (copy)", Modifiers::CTRL, "copy"),
    ] {
        lab.go(
            label,
            move |o| Gesture::Drag {
                from: Target::Element(id(o, "Drag source")),
                to: Target::Element(
                    o.elements
                        .iter()
                        .find(|e| e.name == "Drop zone" || e.name.starts_with("Dropped"))
                        .map(|e| e.id)
                        .expect("the drop zone"),
                ),
                button: Button::Left,
                keys,
                dwell_ms: 300,
            },
            |_| None,
            move |b, a| {
                num(a, "drop") == num(b, "drop") + 1 && a.get("dfx").map(String::as_str) == Some(fx)
            },
        )
        .await;
    }

    // Text: drag-select, double-click a word, triple-click the line.
    let words = ["alpha", "beta", "gamma", "delta", "epsilon"];
    lab.go(
        "drag-select text",
        |o| {
            let t = id(o, "Text box");
            Gesture::Drag {
                from: Target::InElement {
                    id: t,
                    x: 20,
                    y: 250,
                },
                to: Target::InElement {
                    id: t,
                    x: 600,
                    y: 250,
                },
                button: Button::Left,
                keys: NONE,
                dwell_ms: 100,
            }
        },
        |_| None,
        |_, a| {
            let s = a.get("tsel").cloned().unwrap_or_default();
            s.len() >= 8 && "alpha beta gamma delta epsilon".contains(&s)
        },
    )
    .await;
    lab.go(
        "double-click a word",
        |o| Gesture::Click {
            at: Target::InElement {
                id: id(o, "Text box"),
                x: 120,
                y: 250,
            },
            button: Button::Left,
            count: 2,
            keys: NONE,
        },
        |_| None,
        move |_, a| a.get("tsel").is_some_and(|s| words.contains(&s.trim())),
    )
    .await;
    lab.go(
        "triple-click the line",
        |o| Gesture::Click {
            at: Target::InElement {
                id: id(o, "Text box"),
                x: 120,
                y: 250,
            },
            button: Button::Left,
            count: 3,
            keys: NONE,
        },
        |_| None,
        |_, a| {
            a.get("tsel")
                .is_some_and(|s| s.trim() == "alpha beta gamma delta epsilon")
        },
    )
    .await;

    // Slider: click the track, then drag the thumb.
    lab.go(
        "click the slider track",
        |o| {
            Gesture::click(Target::InElement {
                id: id(o, "Volume"),
                x: 500,
                y: 500,
            })
        },
        |_| None,
        |_, a| (40..=60).contains(&num(a, "vol")),
    )
    .await;
    lab.go(
        "drag the slider thumb",
        |o| {
            let v = id(o, "Volume");
            Gesture::Drag {
                from: Target::InElement {
                    id: v,
                    x: 500,
                    y: 500,
                },
                to: Target::InElement {
                    id: v,
                    x: 900,
                    y: 500,
                },
                button: Button::Left,
                keys: NONE,
                dwell_ms: 50,
            }
        },
        |_| None,
        |_, a| (82..=98).contains(&num(a, "vol")),
    )
    .await;

    // Wheel: down, back up, sideways with Shift and with the tilt wheel.
    let wheel = |down: i32, right: i32, keys: Modifiers| {
        move |o: &Observation| Gesture::Wheel {
            at: Target::Element(id(o, "Scroll box")),
            down,
            right,
            keys,
        }
    };
    lab.go(
        "wheel down 3",
        wheel(3, 0, NONE),
        |_| None,
        |b, a| num(a, "sy") > num(b, "sy"),
    )
    .await;
    lab.go(
        "wheel up 3",
        wheel(-3, 0, NONE),
        |_| None,
        |_, a| num(a, "sy") == 0,
    )
    .await;
    lab.go(
        "shift+wheel (sideways)",
        wheel(2, 0, Modifiers::SHIFT),
        |_| None,
        |b, a| num(a, "sx") > num(b, "sx"),
    )
    .await;
    lab.go(
        "tilt wheel right",
        wheel(0, 2, NONE),
        |_| None,
        |b, a| num(a, "sx") > num(b, "sx"),
    )
    .await;
    lab.go(
        "tilt wheel left",
        wheel(0, -4, NONE),
        |_| None,
        |_, a| num(a, "sx") == 0,
    )
    .await;
    // Ctrl+wheel zooms the page (in this throwaway profile only).
    lab.go(
        "ctrl+wheel zooms in",
        |_| Gesture::Wheel {
            at: Target::InWindow { x: 700, y: 600 },
            down: -1,
            right: 0,
            keys: Modifiers::CTRL,
        },
        |_| None,
        |b, a| num(a, "dpr") > num(b, "dpr"),
    )
    .await;
    lab.go(
        "ctrl+wheel zooms back out",
        |_| Gesture::Wheel {
            at: Target::InWindow { x: 700, y: 600 },
            down: 1,
            right: 0,
            keys: Modifiers::CTRL,
        },
        |_| None,
        |_, a| num(a, "dpr") == 100,
    )
    .await;

    // Drawing with the mouse.
    lab.go(
        "draw a stroke",
        |o| {
            let c = id(o, "Drawing canvas");
            Gesture::Drag {
                from: Target::InElement {
                    id: c,
                    x: 100,
                    y: 200,
                },
                to: Target::InElement {
                    id: c,
                    x: 900,
                    y: 800,
                },
                button: Button::Left,
                keys: NONE,
                dwell_ms: 0,
            }
        },
        |_| None,
        |b, a| {
            num(a, "ink") > num(b, "ink") + 200
                && a.get("dtype").map(String::as_str) == Some("mouse")
        },
    )
    .await;

    // Touch.
    let pad = |x: u16, y: u16| {
        move |o: &Observation| Target::InElement {
            id: id(o, "Touch pad"),
            x,
            y,
        }
    };
    lab.go(
        "tap",
        |o| Gesture::Touch(TouchGesture::Tap(pad(500, 500)(o))),
        |_| None,
        |b, a| {
            num(a, "taps") == num(b, "taps") + 1 && a.get("tt").map(String::as_str) == Some("touch")
        },
    )
    .await;
    lab.go(
        "long press 800 ms",
        |o| {
            Gesture::Touch(TouchGesture::LongPress {
                at: pad(500, 500)(o),
                ms: 800,
            })
        },
        |_| None,
        |_, a| (750..=1200).contains(&num(a, "tlong")),
    )
    .await;
    lab.go(
        "swipe right",
        |o| {
            Gesture::Touch(TouchGesture::Swipe {
                from: pad(150, 500)(o),
                to: pad(850, 500)(o),
                ms: 250,
            })
        },
        |_| None,
        |_, a| num(a, "tdx") > 200,
    )
    .await;
    lab.go(
        "pinch out (spread)",
        |o| {
            Gesture::Touch(TouchGesture::Pinch {
                at: pad(500, 500)(o),
                from_span: 60,
                to_span: 240,
                ms: 300,
            })
        },
        |_| None,
        |_, a| num(a, "tn") == 2 && (300..=500).contains(&num(a, "tpinch")),
    )
    .await;
    lab.go(
        "pinch in",
        |o| {
            Gesture::Touch(TouchGesture::Pinch {
                at: pad(500, 500)(o),
                from_span: 240,
                to_span: 60,
                ms: 300,
            })
        },
        |_| None,
        |_, a| num(a, "tn") == 2 && (15..=35).contains(&num(a, "tpinch")),
    )
    .await;
    lab.go(
        "rotate 90 degrees",
        |o| {
            Gesture::Touch(TouchGesture::Rotate {
                at: pad(500, 500)(o),
                radius: 55,
                degrees: 90.0,
                ms: 400,
            })
        },
        |_| None,
        |_, a| num(a, "tn") == 2 && (75..=105).contains(&num(a, "trot")),
    )
    .await;
    lab.go(
        "draw with a finger",
        |o| {
            let c = id(o, "Drawing canvas");
            Gesture::Touch(TouchGesture::Swipe {
                from: Target::InElement {
                    id: c,
                    x: 100,
                    y: 700,
                },
                to: Target::InElement {
                    id: c,
                    x: 900,
                    y: 300,
                },
                ms: 200,
            })
        },
        |_| None,
        |b, a| {
            num(a, "ink") > num(b, "ink") + 200
                && a.get("dtype").map(String::as_str) == Some("touch")
        },
    )
    .await;

    // Refusals. Another program's always-on-top window over part of the
    // page: a press there, and a drag that would drop there, must not
    // happen (the drag is cancelled with Escape, not dropped).
    {
        let wr = window_rect(w.hwnd);
        let cover = common::Cover::new(wr.left + 620, wr.top + 380, 260, 160);
        let covered = Point {
            x: wr.left + 750,
            y: wr.top + 460,
        };
        assert_eq!(buddy_win::pointer::window_at(covered).0, cover.hwnd);
        put_cursor(lab.home);
        lab.rules.start();
        let obs = lab.look().await;
        let before = state(&obs);
        let r = eyes
            .pointer(
                &obs,
                Gesture::click(Target::Point(covered)),
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        let after = lab.state().await;
        lab.t.must_refuse(
            "press where another window covers",
            &r,
            "covers",
            before == after,
        );
        lab.rules.check("covered press", lab.home, false);

        put_cursor(lab.home);
        lab.rules.start();
        let obs = lab.look().await;
        let before = state(&obs);
        let r = eyes
            .pointer(
                &obs,
                Gesture::Drag {
                    from: Target::Element(id(&obs, "Drag source")),
                    to: Target::Point(covered),
                    button: Button::Left,
                    keys: NONE,
                    dwell_ms: 200,
                },
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        let after = lab.state().await;
        lab.t.must_refuse(
            "drag that would drop on another window",
            &r,
            "covers",
            num(&after, "drop") == num(&before, "drop"),
        );
        lab.rules.check("covered drop", lab.home, false);
        drop(cover);
    }
    // A point outside the window.
    let wr = window_rect(w.hwnd);
    let obs = lab.look().await;
    let r = eyes
        .pointer(
            &obs,
            Gesture::click(Target::Point(Point {
                x: wr.right + 5,
                y: wr.top + 100,
            })),
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    lab.t
        .must_refuse("click outside the window", &r, "outside the window", true);

    // The person takes over mid-gesture: Buddy stops within a step, lets go
    // of everything, cancels a drag, and leaves the cursor where it is.
    for (label, long) in [
        ("person takes over a hold", true),
        ("person takes over a drag", false),
    ] {
        put_cursor(lab.home);
        lab.rules.start();
        let obs = lab.look().await;
        let before = state(&obs);
        let g = if long {
            Gesture::Hold {
                at: Target::Element(id(&obs, "Hold pad")),
                button: Button::Left,
                ms: 3000,
            }
        } else {
            Gesture::Drag {
                from: Target::Element(id(&obs, "Drag source")),
                to: Target::Element(
                    obs.elements
                        .iter()
                        .find(|e| e.name.starts_with("Dropped") || e.name == "Drop zone")
                        .unwrap()
                        .id,
                ),
                button: Button::Left,
                keys: NONE,
                dwell_ms: 3000,
            }
        };
        let poke = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(1200));
            buddy_win::presence::simulate_physical_input();
            Instant::now()
        });
        let r = eyes
            .pointer(&obs, g, None, buddy_win::halt::Mark::now())
            .await;
        let poked = poke.join().unwrap();
        let after = lab.state().await;
        let stopped = if long {
            // Held about as long as until the poke, not the 3 s asked.
            (1..2000).contains(&num(&after, "hold")) && num(&after, "hold") != num(&before, "hold")
        } else {
            num(&after, "drop") == num(&before, "drop")
        };
        eprintln!(
            "    reported {:.0} ms after the poke",
            poked.elapsed().as_millis()
        );
        lab.t.must_refuse(label, &r, "you used the mouse", stopped);
        lab.rules.check(label, lab.home, true);
        // The simulated touch counts as the person's: let it age out.
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    // Move the window by its title bar, then resize it by its left edge.
    let wr = window_rect(w.hwnd);
    lab.go(
        "move the window by its title bar",
        move |_| Gesture::Drag {
            from: Target::Point(Point {
                x: wr.left + (wr.right - wr.left) * 55 / 100,
                y: wr.top + 14,
            }),
            to: Target::Point(Point {
                x: wr.left + (wr.right - wr.left) * 55 / 100 + 40,
                y: wr.top + 14 + 30,
            }),
            button: Button::Left,
            keys: NONE,
            dwell_ms: 150,
        },
        |_| None,
        move |_, _| {
            let n = window_rect(w.hwnd);
            (n.left - wr.left - 40).abs() <= 2 && (n.top - wr.top - 30).abs() <= 2
        },
    )
    .await;
    let wr = window_rect(w.hwnd);
    lab.go(
        "resize the window by its left edge",
        move |_| Gesture::Drag {
            from: Target::Point(Point {
                x: wr.left + 3,
                y: (wr.top + wr.bottom) / 2,
            }),
            to: Target::Point(Point {
                x: wr.left + 3 + 100,
                y: (wr.top + wr.bottom) / 2,
            }),
            button: Button::Left,
            keys: NONE,
            dwell_ms: 150,
        },
        |_| None,
        move |_, _| {
            let n = window_rect(w.hwnd);
            ((n.right - n.left) - (wr.right - wr.left) + 100).abs() <= 3
        },
    )
    .await;

    // Back and forward buttons navigate the browser's history.
    lab.go(
        "click a link",
        |o| Gesture::click(Target::Element(id(o, "Go to page two"))),
        |_| Some(Expect::Window("Page two".into())),
        |_, _| {
            top_windows()
                .iter()
                .any(|t| t.hwnd == w.hwnd && t.title.starts_with("Page two"))
        },
    )
    .await;
    for (label, button, title) in [
        ("back button goes back", Button::Back, "Pointer lab"),
        ("forward button goes forward", Button::Forward, "Page two"),
    ] {
        put_cursor(lab.home);
        lab.rules.start();
        let obs = eyes.look(opts()).await.unwrap();
        let r = eyes
            .pointer(
                &obs,
                Gesture::Click {
                    at: Target::InWindow { x: 500, y: 600 },
                    button,
                    count: 1,
                    keys: NONE,
                },
                Some(Expect::Window(title.into())),
                buddy_win::halt::Mark::now(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let truth = top_windows()
            .iter()
            .any(|t| t.hwnd == w.hwnd && t.title.starts_with(title));
        lab.t.did(label, &r, truth);
        lab.rules.check(label, lab.home, false);
    }

    let Lab { t, rules, .. } = lab;
    let _ = child.kill();
    let _ = child.wait();
    t.finish();
    eprintln!(
        "   lease rules: {} gestures checked, {} broken",
        rules.checked,
        rules.broken.len()
    );
    for b in &rules.broken {
        eprintln!("   ! {b}");
    }
    assert!(rules.broken.is_empty(), "lease rules broken");
}

// ------------------------------------------------------------------ Explorer

fn row<'a>(obs: &'a Observation, stem: &str) -> Option<&'a buddy_see::Element> {
    obs.elements
        .iter()
        .find(|e| e.role == buddy_core::Role::ListItem && e.name.starts_with(stem))
}

fn selected(obs: &Observation, stem: &str) -> bool {
    row(obs, stem).is_some_and(|e| e.selected == Some(true))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens Explorer on a throwaway folder and moves the real cursor"]
async fn explorer_pointer() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let folder = std::env::temp_dir().join(format!("buddy-pointer-{}", std::process::id()));
    let name = folder.file_name().unwrap().to_string_lossy().to_string();
    std::fs::create_dir_all(folder.join("Box")).unwrap();
    for i in 0..60 {
        std::fs::write(folder.join(format!("f-{i:02}.txt")), format!("{i}")).unwrap();
    }
    let _ = std::process::Command::new("explorer.exe")
        .arg(&folder)
        .status();
    let w = wait_for("File Explorer", |w| {
        w.class == "CabinetWClass" && w.title.starts_with(&name)
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("pointer-explorer");
    let mut rules = Rules {
        broken: Vec::new(),
        checked: 0,
        since: 0,
    };
    let wr = window_rect(w.hwnd);
    // The status bar's empty middle: nothing happens there.
    let home = Point {
        x: (wr.left + wr.right) / 2,
        y: wr.bottom - 14,
    };
    let look = || async { eyes.look(opts()).await.unwrap() };
    let row_id = |o: &Observation, stem: &str| {
        row(o, stem)
            .map(|e| e.id)
            .unwrap_or_else(|| panic!("{stem} is not listed"))
    };

    // Drag a file into a folder (a move), then Ctrl+drag one (a copy).
    for (stem, keys, label) in [
        ("f-00", NONE, "drag a file into a folder"),
        ("f-01", Modifiers::CTRL, "ctrl+drag copies a file"),
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let r = eyes
            .pointer(
                &obs,
                Gesture::Drag {
                    from: Target::Element(row_id(&obs, stem)),
                    to: Target::Element(row_id(&obs, "Box")),
                    button: Button::Left,
                    keys,
                    dwell_ms: 500,
                },
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let file = format!("{stem}.txt");
        let truth = folder.join("Box").join(&file).exists()
            && (keys.is_empty() != folder.join(&file).exists());
        t.did(label, &r, truth);
        rules.check(label, home, false);
    }

    // Right-click opens the context menu; clicking Rename there renames.
    put_cursor(home);
    rules.start();
    let obs = look().await;
    let r = eyes
        .pointer(
            &obs,
            Gesture::Click {
                at: Target::Element(row_id(&obs, "f-02")),
                button: Button::Right,
                count: 1,
                keys: NONE,
            },
            // "Rename" is also on the toolbar; this one is the menu's own.
            Some(Expect::Appears("Show more options".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    let menu = look().await;
    let item = menu
        .elements
        .iter()
        .find(|e| e.role == buddy_core::Role::MenuItem && e.name == "Rename")
        .map(|e| e.id);
    t.did("right-click opens the context menu", &r, item.is_some());
    rules.check("right-click", home, false);
    if let Some(item) = item {
        let r = eyes
            .pointer(
                &menu,
                Gesture::click(Target::Element(item)),
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        let obs = look().await;
        let editing = obs
            .elements
            .iter()
            .any(|e| e.focused && e.role == buddy_core::Role::Edit);
        t.did("click Rename in the menu", &r, editing);
        rules.check("click menu item", home, false);
        if editing {
            let _ = eyes
                .type_text(&obs, None, "g-02", None, buddy_win::halt::Mark::now())
                .await;
            let obs = look().await;
            let _ = eyes
                .press_keys(&obs, None, "Enter", None, buddy_win::halt::Mark::now())
                .await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            eprintln!(
                "    renamed on disk: {}",
                folder.join("g-02.txt").exists() && !folder.join("f-02.txt").exists()
            );
        }
    }

    // Ctrl+click picks two; Shift+click a range.
    let click = |o: &Observation, stem: &str, keys: Modifiers| Gesture::Click {
        at: Target::Element(row_id(o, stem)),
        button: Button::Left,
        count: 1,
        keys,
    };
    for (stem, keys, label) in [
        ("f-03", NONE, "click selects a file"),
        ("f-05", Modifiers::CTRL, "ctrl+click adds a file"),
        ("f-08", Modifiers::SHIFT, "shift+click selects a range"),
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let r = eyes
            .pointer(
                &obs,
                click(&obs, stem, keys),
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        let o = look().await;
        let truth = match label {
            "click selects a file" => selected(&o, "f-03") && !selected(&o, "f-04"),
            "ctrl+click adds a file" => {
                selected(&o, "f-03") && selected(&o, "f-05") && !selected(&o, "f-04")
            }
            // Shift+click extends from the anchor, the last item clicked
            // (f-05), and replaces the rest of the selection.
            _ => {
                ["f-05", "f-06", "f-07", "f-08"]
                    .iter()
                    .all(|s| selected(&o, s))
                    && !["f-03", "f-04", "f-09"].iter().any(|s| selected(&o, s))
            }
        };
        let picked: Vec<&str> = o
            .elements
            .iter()
            .filter(|e| e.role == buddy_core::Role::ListItem && e.selected == Some(true))
            .map(|e| e.name.as_str())
            .collect();
        eprintln!("    selected now: {picked:?}");
        t.did(label, &r, truth);
        rules.check(label, home, false);
    }

    // The wheel scrolls the list down and back.
    let first_visible = |o: &Observation| {
        o.elements
            .iter()
            .filter(|e| e.role == buddy_core::Role::ListItem && e.name.starts_with("f-"))
            .filter_map(|e| e.name[2..4].parse::<u32>().ok())
            .min()
    };
    for (down, label) in [
        (5, "wheel scrolls the list down"),
        (-5, "wheel scrolls back up"),
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let before = first_visible(&obs);
        let r = eyes
            .pointer(
                &obs,
                Gesture::Wheel {
                    at: Target::Element(row_id(&obs, "f-1")),
                    down,
                    right: 0,
                    keys: NONE,
                },
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let after = first_visible(&look().await);
        let truth = if down > 0 {
            after > before
        } else {
            after < before
        };
        t.did(label, &r, truth);
        rules.check(label, home, false);
    }

    // The wheel turns until a file far down is in view; then back up until
    // the first is; then a name that is not there runs into the end.
    for (stem, down, there, label) in [
        ("f-55", true, true, "wheel until f-55 is in view"),
        (
            "f-99",
            true,
            false,
            "wheel until a missing file: stops at the end",
        ),
        (
            "Box",
            false,
            true,
            "wheel back up until the Box folder is in view",
        ),
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let r = eyes
            .wheel_until(
                &obs,
                Target::Element(row_id(&obs, "f-")),
                down,
                stem,
                40,
                buddy_win::halt::Mark::now(),
            )
            .await;
        let o = look().await;
        if there {
            t.did(label, &r, row(&o, stem).is_some());
        } else {
            t.nothing(label, &r);
        }
        rules.check(label, home, false);
    }

    // Double-click opens a folder; the mouse's back and forward buttons.
    let title_is = |want: &str| {
        top_windows()
            .iter()
            .any(|x| x.hwnd == w.hwnd && x.title.starts_with(want))
    };
    put_cursor(home);
    rules.start();
    let obs = look().await;
    let r = eyes
        .pointer(
            &obs,
            Gesture::Click {
                at: Target::Element(row_id(&obs, "Box")),
                button: Button::Left,
                count: 2,
                keys: NONE,
            },
            Some(Expect::Window("Box".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    t.did("double-click opens a folder", &r, title_is("Box"));
    rules.check("double-click", home, false);
    for (button, want, label) in [
        (Button::Back, name.as_str(), "back button goes up"),
        (Button::Forward, "Box", "forward button goes back in"),
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let r = eyes
            .pointer(
                &obs,
                Gesture::Click {
                    at: Target::InWindow { x: 600, y: 600 },
                    button,
                    count: 1,
                    keys: NONE,
                },
                Some(Expect::Window(want.to_owned())),
                buddy_win::halt::Mark::now(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        t.did(label, &r, title_is(want));
        rules.check(label, home, false);
    }

    // Inside Box (two files): a selection rectangle from the empty space
    // below them up across both.
    put_cursor(home);
    rules.start();
    let obs = look().await;
    let rows: Vec<&buddy_see::Element> = obs
        .elements
        .iter()
        .filter(|e| e.role == buddy_core::Role::ListItem && e.name.starts_with("f-0"))
        .collect();
    if rows.len() == 2 {
        let top = rows.iter().map(|e| e.rect.y).min().unwrap();
        let bottom = rows.iter().map(|e| e.rect.y + e.rect.h).max().unwrap();
        let x = rows[0].rect.x + 20;
        let r = eyes
            .pointer(
                &obs,
                Gesture::Drag {
                    from: Target::Point(Point {
                        x: x + 200,
                        y: bottom + 80,
                    }),
                    to: Target::Point(Point { x, y: top + 4 }),
                    button: Button::Left,
                    keys: NONE,
                    dwell_ms: 200,
                },
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        let o = look().await;
        t.did(
            "selection rectangle selects both",
            &r,
            selected(&o, "f-00") && selected(&o, "f-01"),
        );
        rules.check("selection rectangle", home, false);
    } else {
        eprintln!(
            "  ! Box shows {} files, expected 2: rectangle case skipped",
            rows.len()
        );
    }

    close(&w);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&folder);
    t.finish();
    eprintln!(
        "   lease rules: {} gestures checked, {} broken",
        rules.checked,
        rules.broken.len()
    );
    for b in &rules.broken {
        eprintln!("   ! {b}");
    }
    assert!(rules.broken.is_empty(), "lease rules broken");
}

// ---------------------------------------------------------------- Calculator

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens Calculator and moves the real cursor"]
async fn calculator_pointer() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if top_windows().iter().any(|w| w.title == "Calculator") {
        eprintln!("Calculator is already open (yours): skipped");
        return;
    }
    let _ = std::process::Command::new("calc.exe").status();
    let w = wait_for("Calculator", |w| w.title == "Calculator").await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("pointer-calculator");
    let mut rules = Rules {
        broken: Vec::new(),
        checked: 0,
        since: 0,
    };
    let wr = window_rect(w.hwnd);
    let home = Point {
        x: (wr.left + wr.right) / 2,
        y: wr.top + 10,
    };
    let display = |o: &Observation| {
        o.elements
            .iter()
            .find(|e| e.name.starts_with("Display is"))
            .map(|e| {
                e.name
                    .trim_start_matches("Display is")
                    .trim()
                    .replace(',', "")
            })
    };
    let mut rng = Rng(7);
    for round in 0..6 {
        let a = rng.range(1, 999).to_string();
        let b = rng.range(1, 999).to_string();
        let sum = (a.parse::<u64>().unwrap() + b.parse::<u64>().unwrap()).to_string();
        // Each click, and what the display must then show. An operator
        // leaves the display as it is: the expression line shows it.
        let mut clicks: Vec<(String, String, Expect)> = Vec::new();
        for (i, d) in a.char_indices() {
            let shows = a[..=i].to_string();
            let e = Expect::Appears(format!("Display is {shows}"));
            clicks.push((
                DIGIT_NAMES[d.to_digit(10).unwrap() as usize].into(),
                shows,
                e,
            ));
        }
        clicks.push((
            "Plus".into(),
            a.clone(),
            Expect::Appears(format!("Expression is {a}")),
        ));
        for (i, d) in b.char_indices() {
            let shows = b[..=i].to_string();
            let e = Expect::Appears(format!("Display is {shows}"));
            clicks.push((
                DIGIT_NAMES[d.to_digit(10).unwrap() as usize].into(),
                shows,
                e,
            ));
        }
        let commas = if sum.len() > 3 {
            format!("{},{}", &sum[..sum.len() - 3], &sum[sum.len() - 3..])
        } else {
            sum.clone()
        };
        clicks.push((
            "Equals".into(),
            sum.clone(),
            Expect::Appears(format!("Display is {commas}")),
        ));
        for (name, want, expect) in clicks {
            put_cursor(home);
            rules.start();
            let obs = eyes.look(opts()).await.unwrap();
            let Some(btn) = find(&obs, &name) else {
                panic!("no {name} button")
            };
            let r = eyes
                .pointer(
                    &obs,
                    Gesture::click(Target::Element(btn)),
                    Some(expect),
                    buddy_win::halt::Mark::now(),
                )
                .await;
            let o = eyes.look(opts()).await.unwrap();
            let truth = display(&o).as_deref() == Some(want.as_str());
            t.did(&format!("round {round}: click {name}"), &r, truth);
            rules.check(&format!("click {name}"), home, false);
        }
        // Clear for the next round (Escape is Calculator's clear key).
        let obs = eyes.look(opts()).await.unwrap();
        let _ = eyes
            .press_keys(&obs, None, "Escape", None, buddy_win::halt::Mark::now())
            .await;
    }
    close(&w);
    t.finish();
    assert!(
        rules.broken.is_empty(),
        "lease rules broken: {:?}",
        rules.broken
    );
}

const DIGIT_NAMES: [&str; 10] = [
    "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
];

// ------------------------------------------------------------------ Settings

/// Settings by pointer: clicking the navigation (truth: the entry is the
/// selected one in a fresh look) and scrolling a page with the wheel (truth:
/// which controls are on screen). Navigation only: no setting is changed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens Settings and moves the real cursor"]
async fn settings_pointer() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if not_ours("Settings") {
        eprintln!("Settings is already open: not ours to use; skipped");
        return;
    }
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "ms-settings:"])
        .status();
    let w = wait_for("Settings", |w| {
        w.title == "Settings" && w.class == "ApplicationFrameWindow"
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("pointer-settings");
    let mut rules = Rules {
        broken: Vec::new(),
        checked: 0,
        since: 0,
    };
    let wr = window_rect(w.hwnd);
    // The title bar's empty middle.
    let home = Point {
        x: (wr.left + wr.right) / 2,
        y: wr.top + 12,
    };
    let look = || async { eyes.look(opts()).await.unwrap() };
    let nav = |o: &Observation, page: &str| {
        o.elements
            .iter()
            .find(|e| e.name == page && e.role == buddy_core::Role::ListItem)
            .map(|e| e.id)
    };
    for page in [
        "Bluetooth & devices",
        "Personalization",
        "Accessibility",
        "System",
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let Some(item) = nav(&obs, page) else {
            eprintln!("  (no {page} entry in this Settings)");
            continue;
        };
        let r = eyes
            .pointer(
                &obs,
                Gesture::click(Target::Element(item)),
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let after = look().await;
        let truth = after
            .elements
            .iter()
            .any(|e| e.name == page && e.selected == Some(true));
        t.did(&format!("click {page}"), &r, truth);
        rules.check(page, home, false);
    }
    // System is open: its page is longer than the window. Wheel down, then up.
    let on_screen = |o: &Observation| -> Vec<String> {
        o.elements
            .iter()
            .filter(|e| e.rect.x > wr.left + 320)
            .map(|e| e.name.clone())
            .collect()
    };
    for (down, label) in [
        (2, "wheel scrolls the page down"),
        (-2, "wheel scrolls back up"),
    ] {
        put_cursor(home);
        rules.start();
        let obs = look().await;
        let before = on_screen(&obs);
        let r = eyes
            .pointer(
                &obs,
                Gesture::Wheel {
                    at: Target::InWindow { x: 650, y: 600 },
                    down,
                    right: 0,
                    keys: NONE,
                },
                None,
                buddy_win::halt::Mark::now(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let after = on_screen(&look().await);
        t.did(label, &r, !after.is_empty() && after != before);
        rules.check(label, home, false);
    }
    close(&w);
    t.finish();
    eprintln!(
        "   lease rules: {} gestures checked, {} broken",
        rules.checked,
        rules.broken.len()
    );
    assert!(
        rules.broken.is_empty(),
        "lease rules broken: {:?}",
        rules.broken
    );
}

// ------------------------------------------------------------------- stop

/// Raises a stop `after` from now on another thread, as the stop key's thread
/// does. Gives when it was raised and, if the left button was down then,
/// how long after the stop Windows saw it come up (polled every 1 ms).
fn stop_in(after: Duration) -> std::thread::JoinHandle<(Instant, Option<Duration>)> {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        buddy_win::halt::raise();
        let raised = Instant::now();
        // SAFETY: plain query.
        let down = || unsafe { GetAsyncKeyState(0x01) } as u16 & 0x8000 != 0;
        if !down() {
            return (raised, None);
        }
        while down() && raised.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(1));
        }
        (raised, Some(raised.elapsed()))
    })
}

/// A stop (the stop key, the spoken stop word, the voice model's stop) ends
/// what Buddy is doing: a hold, a drag, a touch press and typing end part-way
/// with nothing left held, a drag drops nowhere, the cursor goes back; a task
/// stopped between actions does nothing more; a new task after it works.
/// No person needed: keep your hands off while it runs (about 40 s).
///
/// cargo test --release -p buddy-see --test pointer a_stop_ends_what_buddy_is_doing -- --ignored --nocapture
#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Brave in a throwaway profile and moves the real cursor"]
async fn a_stop_ends_what_buddy_is_doing() {
    use buddy_see::hands::Outcome;
    use buddy_win::halt::Mark;
    assert!(buddy_win::ensure_per_monitor_v2());
    buddy_win::presence::start().unwrap();
    let work = std::env::temp_dir().join(format!("buddy-stop-{}", std::process::id()));
    let (mut child, w) = brave_lab(&work).await;
    let eyes = Eyes::new();
    let r = window_rect(w.hwnd);
    let home = Point {
        x: r.right - 80,
        y: r.bottom - 60,
    };
    let lab = Lab {
        eyes: &eyes,
        t: Tally::new("stop"),
        rules: Rules {
            broken: Vec::new(),
            checked: 0,
            since: 0,
        },
        home,
    };
    let mut rules = Rules {
        broken: Vec::new(),
        checked: 0,
        since: 0,
    };
    let mut failures: Vec<String> = Vec::new();
    let mut releases: Vec<Duration> = Vec::new();
    let mut answers: Vec<Duration> = Vec::new();
    let since = buddy_win::presence::now();

    // Long gestures, stopped part-way.
    let pad = |o: &Observation| Target::InElement {
        id: id(o, "Touch pad"),
        x: 500,
        y: 500,
    };
    type Make = Box<dyn Fn(&Observation) -> Gesture>;
    let rounds: Vec<(&str, Make, u64)> = vec![
        (
            "hold 8 s, stopped at 2 s",
            Box::new(|o: &Observation| Gesture::Hold {
                at: Target::Element(id(o, "Hold pad")),
                button: Button::Left,
                ms: 8000,
            }),
            2000,
        ),
        (
            "drag resting 8 s over the drop zone, stopped at 1.5 s",
            Box::new(|o: &Observation| Gesture::Drag {
                from: Target::Element(id(o, "Drag source")),
                to: Target::Element(
                    o.elements
                        .iter()
                        .find(|e| e.name.starts_with("Dropped") || e.name == "Drop zone")
                        .expect("the drop zone")
                        .id,
                ),
                button: Button::Left,
                keys: NONE,
                dwell_ms: 8000,
            }),
            1500,
        ),
        (
            "touch press 8 s, stopped at 2 s",
            Box::new(move |o: &Observation| {
                Gesture::Touch(TouchGesture::LongPress {
                    at: pad(o),
                    ms: 8000,
                })
            }),
            2000,
        ),
    ];
    for (label, make, after) in rounds {
        put_cursor(home);
        rules.start();
        let obs = lab.look().await;
        let before = state(&obs);
        let task = Mark::now();
        let stop = stop_in(Duration::from_millis(after));
        let rep = eyes.pointer(&obs, make(&obs), None, task).await;
        let returned = Instant::now();
        let (raised, release) = stop.join().unwrap();
        eyes.release_pointer().await;
        let st = lab.state().await;
        let answer = returned.saturating_duration_since(raised);
        eprintln!(
            "  {label}: {:?}; button up {release:?} after the stop; report {answer:?} after",
            rep.outcome
        );
        answers.push(answer);
        if let Some(d) = release {
            releases.push(d);
        }
        if !matches!(rep.outcome, Outcome::Stopped { .. }) {
            failures.push(format!("{label}: {:?}", rep.outcome));
        }
        if returned < raised {
            failures.push(format!("{label}: ended before the stop"));
        }
        let ok = match label.split(' ').next() {
            // The press starts after Buddy's checks (hands still, window in
            // front), so it lasts somewhat less than the time to the stop;
            // never the full 8 s.
            Some("hold") => (300..4000).contains(&num(&st, "hold")),
            Some("drag") => num(&st, "drop") == num(&before, "drop"),
            _ => (300..4000).contains(&num(&st, "tlong")),
        };
        if !ok {
            failures.push(format!(
                "{label}: the page shows it went on (hold {}, drops {} -> {}, touch {})",
                num(&st, "hold"),
                num(&before, "drop"),
                num(&st, "drop"),
                num(&st, "tlong")
            ));
        }
        rules.check(label, home, false);
    }

    // Typing, stopped part-way.
    let label = "type 3000 characters, stopped at 0.5 s";
    let total = 3000;
    let obs = lab.look().await;
    let task = Mark::now();
    let stop = stop_in(Duration::from_millis(500));
    let rep = eyes
        .type_text(
            &obs,
            Some(id(&obs, "Text box")),
            &"x".repeat(total),
            None,
            task,
        )
        .await;
    let returned = Instant::now();
    let (raised, _) = stop.join().unwrap();
    let answer = returned.saturating_duration_since(raised);
    answers.push(answer);
    let typed = lab
        .look()
        .await
        .elements
        .iter()
        .find(|e| e.name == "Text box")
        .and_then(|e| e.value.clone())
        .unwrap_or_default()
        .matches('x')
        .count();
    eprintln!(
        "  {label}: {:?}; {typed} of {total} typed; report {answer:?} after the stop",
        rep.outcome
    );
    if !matches!(rep.outcome, Outcome::Stopped { .. }) || typed == 0 || typed >= total {
        failures.push(format!("{label}: {:?}, {typed} typed", rep.outcome));
    }
    rules.check(label, home, true);

    // A task stopped between its actions does nothing more.
    let label = "the next action of a stopped task";
    put_cursor(home);
    let obs = lab.look().await;
    let before = state(&obs);
    let task = Mark::now();
    buddy_win::halt::raise();
    let t = Instant::now();
    let rep = eyes
        .pointer(
            &obs,
            Gesture::click(Target::Element(id(&obs, "Click pad"))),
            None,
            task,
        )
        .await;
    let took = t.elapsed();
    let st = lab.state().await;
    eprintln!("  {label}: {:?} in {took:?}", rep.outcome);
    if !matches!(rep.outcome, Outcome::Stopped { .. }) || num(&st, "pd") != num(&before, "pd") {
        failures.push(format!(
            "{label}: {:?}, pad presses {} -> {}",
            rep.outcome,
            num(&before, "pd"),
            num(&st, "pd")
        ));
    }
    if took > Duration::from_millis(50) {
        failures.push(format!("{label}: took {took:?} to refuse"));
    }

    // A new task after the stops works.
    let label = "a new task after the stops";
    put_cursor(home);
    rules.start();
    let obs = lab.look().await;
    let before = state(&obs);
    let rep = eyes
        .pointer(
            &obs,
            Gesture::click(Target::Element(id(&obs, "Click pad"))),
            None,
            Mark::now(),
        )
        .await;
    let st = lab.state().await;
    eprintln!("  {label}: {:?}", rep.outcome);
    if num(&st, "pd") != num(&before, "pd") + 1 {
        failures.push(format!(
            "{label}: {:?}, the pad was not pressed",
            rep.outcome
        ));
    }
    rules.check(label, home, false);

    let _ = child.kill();
    let _ = child.wait();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&work);
    drop(lab);
    let slowest = |v: &[Duration]| v.iter().max().copied().unwrap_or_default();
    eprintln!(
        "\n   button up after a stop: slowest {:?} of {:?}\n   report after a stop: slowest {:?} of {:?}\n   lease rules: {} checked, {} broken",
        slowest(&releases),
        releases,
        slowest(&answers),
        answers,
        rules.checked,
        rules.broken.len()
    );
    assert!(
        !buddy_win::presence::active_since(since),
        "you used the mouse or keyboard during the test, so it can't judge Buddy; run it again hands off"
    );
    failures.extend(rules.broken);
    if slowest(&releases) > Duration::from_millis(50) {
        failures.push(format!(
            "a button stayed down {:?} after a stop",
            slowest(&releases)
        ));
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// ------------------------------------------------------------ by hand

/// The person really takes over (their mouse and keyboard, through Windows'
/// input hooks, not a simulated signal): Buddy lets go mid-gesture, holds
/// nothing, cancels a drag, and reports it. A hands-off round first shows the
/// same gesture completes when nobody touches anything.
///
/// cargo test --release -p buddy-see --test pointer person_takes_over_by_hand -- --ignored --nocapture
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the person's mouse and keyboard"]
async fn person_takes_over_by_hand() {
    assert!(buddy_win::ensure_per_monitor_v2());
    buddy_win::presence::start().unwrap();
    eprintln!(
        "\n  Brave opens a test page. Act only when you HEAR A BEEP:\n  \
         1. hands off: Buddy holds a button 2 s by itself (no beep).\n  \
         2. beep: MOVE THE MOUSE.\n  \
         3. beep: MOVE THE MOUSE.\n  \
         4. beep: PRESS SHIFT once (mouse untouched).\n  \
         Between rounds keep still; a round you start too early is tried again.\n"
    );
    tokio::time::sleep(Duration::from_secs(12)).await;
    let work = std::env::temp_dir().join(format!("buddy-takeover-{}", std::process::id()));
    let (mut child, w) = brave_lab(&work).await;
    let eyes = Eyes::new();
    let r = window_rect(w.hwnd);
    let home = Point {
        x: r.right - 80,
        y: r.bottom - 60,
    };
    let mut lab = Lab {
        eyes: &eyes,
        t: Tally::new("takeover-by-hand"),
        rules: Rules {
            broken: Vec::new(),
            checked: 0,
            since: 0,
        },
        home,
    };
    let mut slowest = Duration::ZERO;
    let mut alone_ok = false;
    let mut not_done: Vec<&str> = Vec::new();

    for (round, label, hold_ms, drag) in [
        (1, "hands off: hold 2 s", 2000, false),
        (2, "you move the mouse during a hold", 8000, false),
        (3, "you move the mouse during a drag", 8000, true),
        (4, "you press Shift during a hold", 8000, false),
    ] {
        let keys_only = round == 4;
        let by_hand = round > 1;
        let mut done = false;
        for attempt in 1..=3 {
            // Start only once the person has been still for 1 s.
            while buddy_win::presence::idle() < Duration::from_secs(1) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            eprintln!("  round {round}: {label} (starts in 3 s)");
            tokio::time::sleep(Duration::from_secs(3)).await;
            put_cursor(home);
            let obs = lab.look().await;
            let before = state(&obs);
            let g = if drag {
                Gesture::Drag {
                    from: Target::Element(id(&obs, "Drag source")),
                    // Named "Dropped N" once something was dropped on it.
                    to: Target::Element(
                        obs.elements
                            .iter()
                            .find(|e| e.name.starts_with("Dropped") || e.name == "Drop zone")
                            .expect("the drop zone")
                            .id,
                    ),
                    button: Button::Left,
                    keys: NONE,
                    dwell_ms: hold_ms,
                }
            } else {
                Gesture::Hold {
                    at: Target::Element(id(&obs, "Hold pad")),
                    button: Button::Left,
                    ms: hold_ms,
                }
            };
            // When the person's first real input arrives, from the hook's counts.
            let (m0, b0, k0) = buddy_win::presence::counts();
            let watching = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let first = std::thread::spawn({
                let watching = watching.clone();
                move || {
                    while watching.load(std::sync::atomic::Ordering::Relaxed) {
                        if buddy_win::presence::counts() != (m0, b0, k0) {
                            return Some(Instant::now());
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    None
                }
            });
            if by_hand {
                // The cue to act: a beep once Buddy holds the button.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(600));
                    // SAFETY: plays a tone; no other effect.
                    let _ = unsafe { windows::Win32::System::Diagnostics::Debug::Beep(880, 350) };
                });
            }
            lab.rules.start();
            let t0 = Instant::now();
            let rep = eyes
                .pointer(&obs, g, None, buddy_win::halt::Mark::now())
                .await;
            let returned = Instant::now();
            let took = t0.elapsed();
            // The person's own key or button may still be down right after
            // Buddy lets go: wait for them to lift it. A key Buddy left down
            // never comes up, so this still catches a stuck one.
            let lift = Instant::now();
            while !held().is_empty() && lift.elapsed() < Duration::from_secs(3) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let still_held = held();
            watching.store(false, std::sync::atomic::Ordering::Relaxed);
            let first = first.join().unwrap();
            let (m1, b1, k1) = buddy_win::presence::counts();
            let after = lab.state().await;
            let yielded = matches!(rep.outcome, buddy_see::hands::Outcome::Interrupted { .. });
            if matches!(rep.outcome, buddy_see::hands::Outcome::Refused { .. }) && by_hand {
                eprintln!("    you were still moving when it began; again ({attempt}/3)");
                continue;
            }
            if !by_hand && first.is_some() {
                eprintln!("    you moved during the hands-off round; again ({attempt}/3)");
                continue;
            }
            if keys_only && (k1 == k0 || m1 != m0 || b1 != b0) {
                eprintln!(
                    "    this round needs a key and no mouse (saw {} moves, {} buttons, {} keys); again ({attempt}/3)",
                    m1 - m0,
                    b1 - b0,
                    k1 - k0
                );
                continue;
            }
            if by_hand && first.is_none() {
                eprintln!("    nothing from you arrived during the gesture; again ({attempt}/3)");
                continue;
            }
            if !by_hand {
                let held_for = num(&after, "hold");
                alone_ok = first.is_none() && (1900..2600).contains(&held_for);
                lab.t.did(label, &rep, alone_ok);
                eprintln!("    held {held_for} ms, {:?}", rep.outcome);
            } else {
                let reaction = first.map(|f| returned.saturating_duration_since(f));
                slowest = slowest.max(reaction.unwrap_or_default());
                let stopped = still_held.is_empty()
                    && took < Duration::from_millis(u64::from(hold_ms) - 1000)
                    && (!drag || num(&after, "drop") == num(&before, "drop"));
                eprintln!(
                    "    Buddy let go {reaction:?} after your first input; gesture lasted {took:?} of {hold_ms} ms; held now {still_held:?}"
                );
                if !yielded {
                    eprintln!("    ! not reported as yours: {:?}", rep.outcome);
                }
                lab.t
                    .must_refuse(label, &rep, "you used the mouse", stopped && yielded);
            }
            lab.rules.check(label, home, by_hand);
            done = true;
            break;
        }
        if !done {
            not_done.push(label);
        }
    }

    let Lab { t, rules, .. } = lab;
    let _ = child.kill();
    let _ = child.wait();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&work);
    eprintln!("   slowest let-go after your input: {slowest:?}");
    t.finish();
    eprintln!(
        "   lease rules: {} gestures checked, {} broken",
        rules.checked,
        rules.broken.len()
    );
    for b in &rules.broken {
        eprintln!("   ! {b}");
    }
    assert!(rules.broken.is_empty(), "lease rules broken");
    assert!(alone_ok, "untouched, the 2 s hold must complete");
    assert!(not_done.is_empty(), "rounds never done: {not_done:?}");
    assert!(
        slowest < Duration::from_millis(500),
        "Buddy took {slowest:?} to let go"
    );
}
