# Buddy — a Windows desktop assistant in Rust (build plan v1, 2026-12-23)

## 1. Goal and non-goals
- **Goal:** a voice-first assistant for Windows 11 that understands multi-step requests, operates apps through their real controls, shows its own pointer, never fights the user for the mouse, and confirms every action actually worked.
- **Non-goals for v1:** macOS/Linux, a settings UI (config is a TOML file plus hotkeys), browser-extension automation, unattended operation while the PC is locked.
- **Lesson from Opensky:** most of its failures (issues #610, #648, #608, #580, #611) come from four things: pixel-only targeting, mixing DIP and physical coordinates, fixed timeouts that slow PCs miss, and helper processes. Rust alone fixes none of them. The design below does.

## 2. Verified facts this plan depends on (re-check at scaffold time)
- **Gemini Live** (`wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`):
  - Audio in: 16-bit PCM, 16 kHz, mono, sent in 20–40 ms chunks. Audio out: 24 kHz.
  - Video: JPEG/PNG frames, at most 1 fps.
  - Session limits without compression: audio-only 15 min, audio+video 2 min. `contextWindowCompression.slidingWindow` removes the cap.
  - Connection lifetime: about 60 min on `gemini-live-1` and `gemini-4-live`. `goAway` arrives first. Resume with `sessionResumption` handles.
  - Clients that stay silent for 120 s are closed with code 1008. Send keep-alive silence or end the session cleanly.
  - Function calling: NON_BLOCKING by default. Scheduling options are INTERRUPT, WHEN_IDLE, SILENT. The client must send `toolResponse`.
  - Thinking: `thinkingLevel` MINIMAL/LOW/MEDIUM/HIGH. LOW and above force NON_BLOCKING tools with no scheduling.
  - Voice activity detection (VAD): automatic, with sensitivity, `prefixPaddingMs` and `silenceDurationMs` (500–800 ms recommended). It can be disabled in favour of client `activityStart`/`activityEnd`.
  - Interruption: barge-in sends `interrupted`, and the client must flush its playback buffer.
  - Transcription: `inputAudioTranscription` and `outputAudioTranscription`.
- **Gemini free tier** (rate-limits page): `gemini-live-1` allows 5 RPM, 65k TPM, 20 requests per day and 5 concurrent sessions. `gemini-4-live` allows 65k TPM, with RPM and RPD not set. Audio costs about 25 tokens/s. → Send screen frames on demand, not as a 1 fps stream.
- **Ollama Cloud is NOT free.** The $0 plan is pay-per-token with 3 concurrent requests. Pro is $20/mo with $60 of credits.
  - API: `https://ollama.com/api/chat` (native) or `https://ollama.com/v1` (OpenAI-compatible), with `Authorization: Bearer <key>`.
  - Models tagged vision+tools include `kimi-k3`, `glm-5.4`, `gemma4`, `mistral-large-4` and `deepseek-v4.1-flash`.
  - Structured outputs are not supported on cloud models.
  - Ollama states prompts are not logged or trained on.
  - → Use it as an optional, budget-capped second brain, never as a hard dependency.
- **Windows facts:**
  - There is exactly one system cursor and one keyboard focus per session. A second independent real pointer is impossible on the user's desktop.
  - Low-level hooks mark injected events with `LLMHF_INJECTED` / `LLKHF_INJECTED`, so the user's hand can be told apart from our input exactly.
  - Windows silently removes a low-level hook that exceeds `LowLevelHooksTimeout`.
  - UIPI blocks input into elevated windows unless we are elevated or `uiAccess`.
  - The secure desktop (UAC, lock screen) cannot be automated.
  - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` keeps our overlay out of screenshots.
  - `Windows.Media.Ocr` is a free on-device OCR engine.

## 3. Architecture (one process, a few dedicated threads, no helper executables)
```
 mic ─► Audio (cpal→rubato 16k→Silero VAD) ─► Voice link (Gemini Live WS) ◄─► speaker (24k)
                                                   │ tool calls (do_task, answer, stop, confirm)
                                                   ▼
 hotkeys/LL hooks ─► Supervisor (state machine, kill switch, consent) ─► Task engine (observe→plan→act→verify)
                                                   │                          │
                                     Perception (WGC capture, UIA tree,       Actuators (UIA patterns, keyboard,
                                     OCR, change detection)                    borrowed-pointer mouse, overlay cursor)
```
- **Voice link (ears and mouth).** Gemini Live holds the conversation, understands intent, asks clarifying questions and narrates progress. It gets a small tool set:
  - `do_task(goal, constraints)` (NON_BLOCKING);
  - `get_screen_summary()`;
  - `confirm(answer)`;
  - `stop()`;
  - `remember(fact)`.
- **Task engine (hands).** An observe→plan→act→verify loop that runs while Live keeps talking.
  - It reports through `toolResponse` with WHEN_IDLE for progress and INTERRUPT for questions and blockers.
  - Its planner is a pluggable `trait Brain`: Gemini `generateContent` (free tier, model ID set in config), Ollama Cloud (optional, budget-capped) or Live itself for one-step tasks.
- **Supervisor.** Owns cancellation (`CancellationToken` passed to every await), the consent policy, budgets (steps, tokens, money, time) and the single "who owns input right now" lease.

## 4. Coordinates: one space, no conversions
- Declare Per-Monitor-V2 DPI awareness in the app manifest. Every rectangle from UIA, Win32 and WGC is then in physical virtual-desktop pixels.
- The model never emits raw pixels when an element exists. It picks element IDs (set-of-marks).
- When it must point at a spot (a canvas or game), it returns 0–1000 coordinates on the exact captured monitor image. One function maps that to `monitor.origin + v*size/1000`, using the capture's own size.
- Mouse injection uses `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, normalised over `SM_X/Y/CX/CYVIRTUALSCREEN`.
- Unit tests cover mixed DPI (100/125/150/225%), negative-origin monitors and portrait monitors.

## 5. Perception: understand before acting
- **Capture:** `windows-capture` (Windows.Graphics.Capture), per monitor or per window. Frames are BGRA in physical pixels, with dirty-region change detection.
- **UIA** (`uiautomation` crate) on a dedicated MTA thread:
  - snapshot the foreground window with a `CacheRequest` (name, role, bounds, enabled, patterns, `IsPassword`, `IsOffscreen`);
  - cap it at about 400 elements and a time budget;
  - subscribe to Focus, StructureChanged and PropertyChanged events instead of polling.
- **Set-of-marks:** draw small numbered tags on a copy of the screenshot and send it with a compact element table (`id role "name" bbox state`). The model answers with `{action, element_id}`. This replaces Opensky-style pixel guessing.
- **OCR fallback:** `Windows.Media.Ocr` on regions where UIA is empty (games, canvas, remote desktop, some Electron apps).
- **Window model:** process, title, monitor, elevation, cloaked/minimised flags. Elevated targets are reported up front, not discovered by a failed click.

## 6. Acting: like a person, without stealing the mouse
1. **Semantic first, no cursor.**
   - UIA patterns: Invoke, Toggle, SelectionItem, ExpandCollapse, `Value.SetValue`, Scroll/ScrollItem, `LegacyIAccessible.DoDefaultAction`.
   - Then confirm the effect through a UIA event or property change.
2. **Keyboard** (`SendInput` with scan codes, Unicode for text).
   - Only after verifying `GetForegroundWindow()` and the focused element are exactly the target.
   - Never into `IsPassword` fields.
3. **Borrowed pointer.** For clicks, drags and hovers that need the real cursor:
   - wait until the user's hand has been still for 300 ms (LL hook, non-injected events only);
   - save the cursor, move, click, restore;
   - total ≤ 30 ms;
   - abort instantly if a physical event arrives mid-lease;
   - hover menus hold the lease visibly (overlay turns amber) until done.
- **One pointer, shared (decided 2026-12-23).** Buddy uses the real cursor; there is no second, Buddy-only pointer or overlay. While the user moves the mouse or types, Buddy does not touch input; if the user does so during a Buddy action, Buddy stops at once and gives control back.
- **Optional isolation mode (later):** run tasks inside a Hyper-V VM or Windows Sandbox. Buddy then has a fully independent pointer and keyboard.

## 7. Verification, recovery, safety
- Every action carries an `Expectation`: focus moves to X, element Y appears or disappears, value equals text, the region changes, the window title changes.
  - The verifier checks it with UIA events first and pixel/OCR diffs second.
  - Timeouts adapt to the measured speed of the machine.
- **Retries:**
  - read-only and idempotent steps (re-snapshot, re-focus) may retry automatically;
  - clicks and typing never auto-retry: the engine re-observes and re-plans.
  - Moving or animated targets are handled by element identity, not pixel equality.
- **Consent:** the planner classifies each step as none, send, pay, delete, install, run or credentials. Anything other than none needs a spoken or keyed "yes" after Buddy reads back exactly what will happen.
- **Kill switch:** a global hotkey and the spoken word "stop" (local VAD plus Live transcript) cancel the token within 100 ms, release the lease and leave every key up.
- **Privacy:**
  - no frames are sent while idle;
  - a per-app denylist (password managers, banking) blanks those windows before upload;
  - API keys go in Windows Credential Manager, never in the TOML.

## 8. Audio and key mapping (no UI)
- `cpal` WASAPI capture → `rubato` resample to 16 kHz mono → local Silero VAD (`ort`) as noise gate and barge-in detector → 20 ms chunks to Live. Echo is handled by muting uplink during TTS, or by the WASAPI communications endpoint's AEC.
- **Modes:**
  - push-to-talk (hold key, via LL keyboard hook);
  - toggle;
  - conversation (Live's server VAD);
  - optional wake word later (candidate: `rustpotter`, to evaluate).
- **`buddy.toml`:** hotkeys (`talk`, `stop`, `pause`, `repeat_last`), voice, model IDs per role, budgets, denylist, consent levels, pointer speed. It hot-reloads.

## 9. Rust stack (pin versions at scaffold; all checked for maintenance first)
`tokio`, `tokio-tungstenite` (Live WS), `reqwest`+`serde` (Gemini REST / Ollama), `windows` (Win32/WinRT bindings), `uiautomation`, `windows-capture`, `cpal`, `rubato`, `ort` (Silero), `image`/`fast_image_resize`+JPEG encoder, `tracing`+`tracing-appender` (structured logs, frames redacted), `thiserror`/`anyhow`, `toml`+`notify`, `keyring`.

Workspace crates:
- `buddy-core`: supervisor, task engine, types;
- `buddy-voice`: audio, VAD, Live client;
- `buddy-brain`: Gemini/Ollama planners behind `trait Brain`;
- `buddy-see`: capture, UIA, OCR, set-of-marks;
- `buddy-act`: input, lease, overlay;
- `buddy-app`: tray-less daemon and config.

## 10. Milestones (each ends with a measurable acceptance test)
- **M0. Skeleton.** Workspace, config, logging, kill-switch hotkey, PMv2 manifest.
  - *Accept:* the stop hotkey works within 100 ms under load.
- **M1. Eyes.** WGC capture per monitor, UIA snapshot, set-of-marks render, OCR.
  - *Accept:* element boxes align within 2 px with the screenshot at 100/125/150/225% DPI on two monitors.
- **M2. Hands.** Every action is an intent on an element with an expected effect, and reports what actually happened: `act(element, verb, expectation) -> Verified(changes) | NoEffect | Unexpected(changes) | Refused(reason)`.
  - *Build order:*
    1. element identity, re-checked right before every action (never act on a stale element);
    2. semantic actions (Invoke, Toggle, SelectionItem, ExpandCollapse, Value, ScrollItem), each with its own read-back check;
    3. a before/after change report for every action;
    4. keyboard only into the verified focus, every held key released on stop or error;
    5. input ownership: the user's own input pauses Buddy; pointer use as a short lease with the cursor put back.
  - *Rules:* no automatic retry of press, type or send (the brain decides); refuse password fields for typing and elevated windows up front; timeouts adapt to each app's measured speed.
  - *Accept:* 200+ scripted actions on real system apps (Settings: navigation and search only, Explorer in a temp folder, Calculator, Brave with a throwaway profile, and a few more), with ≥99% verified success, 0 false "verified", 0 actions on a wrong element.
  - *Accept:* 0 actions while the user's hand moves; the cursor is put back every time.
  - *Accept:* failure cases handled: element gone mid-action, a dialog interrupts, the app hangs, an elevated target, the user grabs the mouse, stop pressed mid-typing.
  - *Finalization:* measured action latency, no leaks over long runs, every action logged; Buddy behaves as a system controller that knows whether each step worked, not a button clicker.
  - *Status (2026-12-23), measured* (`cargo test --release -p buddy-see --test acceptance -- --ignored --nocapture --test-threads=1`; every action logged to `target/tmp/acceptance/`):
    - truth read independently after every action (arithmetic model, the disk, the page's own state line, the control's state in a new look): Calculator 98/98, Explorer 39/39, Brave 46/46, Settings 25/25 (11 pages twice, 3 searches; nothing changed) verified and correct; Character Map 12/12 correct (11 verified, a click on blank background rightly not); refusals 11/11 right; 0 false "verified", 0 wrong refusals. Actions the person's own mouse or keyboard touched are reported as such and kept out of the score.
    - failure cases on real apps: outdated look, closed window, disabled, password, unknown control, Ctrl+Alt+Delete, administrator window (press, keys, type, click), the person busy (Buddy waits, then does not act), the person starts mid-typing (stops within 32 characters), another window jumps in front mid-typing (0 keystrokes reach it).
    - pointer: every click puts the cursor back; clicks on drawn content (no control) are verified by the pixels at the spot, and a click on blank background is not called done.
    - soak: 300 Calculator actions, 300 verified; from action 50 to 300 memory +0.6 MB, handles +2, GDI 0.
    - latency: action 6-15 ms median (Settings 103 ms: it switches pages before the selection reads back); settle 47 ms median with an expectation, ~330 ms without one (waits for 250 ms of stable screen).
    - not covered yet: an app hanging during an action (the timeout path is in code, not exercised on a real app in M2).
- **M3. Voice.** Live session with compression and resumption, push-to-talk, barge-in, transcripts.
  - *Accept:* a 30-minute session survives `goAway`.
  - *Accept:* "stop" interrupts within 300 ms.
- **M4. Brain.** `do_task` loop with set-of-marks planning, expectations and re-planning.
  - *Accept:* a 25-task benchmark (open, find, fill, navigate, multi-app) runs with success rate, wrong-click rate, steps and latency logged.
  - *Accept:* wrong clicks below 1%.
- **M5. Buddy behaviour.** Clarifying questions, progress narration, consent read-backs, memory of preferences, cost and budget meters.
- **M6. Hardening.** Slow-PC profile (4 GB, old i5), antivirus-friendly signed single binary, mixed-DPI and elevated-window tests, crash-safe key release.

## 11. Risks and open questions
- Free Gemini quotas may be too small for daily use. Measure tokens per task in M4, then decide on paid Gemini, Ollama Cloud credits or a local model.
- UIA coverage gaps (games, canvas, some Electron apps): fall back to OCR plus 0–1000 pointing, with stricter verification.
- Live model IDs and their free limits change often. Keep them in config and probe them at startup.
- Verify that crate APIs (`windows-capture`, `uiautomation`) still match this plan before M1.
