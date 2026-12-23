# Buddy — a Windows desktop assistant in Rust (build plan v1, 2026-12-23)

## 1. Goal and non-goals
- **Goal:** a voice-first assistant for Windows 11 that understands multi-step requests, operates apps through their real controls, shares the one real pointer without ever fighting the user for it, and confirms every action actually worked.
- **Non-goals for v1:** macOS/Linux, a settings UI (config is a TOML file plus hotkeys), browser-extension automation, unattended operation while the PC is locked.
- **Lesson from Opensky:** most of its failures (issues #610, #648, #608, #580, #611) come from four things: pixel-only targeting, mixing DIP and physical coordinates, fixed timeouts that slow PCs miss, and helper processes. Rust alone fixes none of them. The design below does.

## 2. Verified facts this plan depends on (re-check at scaffold time)
- **Gemini Live** (re-checked 2026-12-23 on Google's docs, now at aistudio.google.com/docs/live-api; the API is labelled preview):
  - Endpoint `wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`. Google advises ephemeral tokens for apps shipped to strangers; Buddy runs on its owner's PC with the owner's key, which is the server-to-server case (the key stays in Credential Manager). How the raw key is passed is not stated: try the `x-goog-api-key` header, then `?key=`, and record which works.
  - Models: `gemini-live-1` (GA, recommended, 128K context); `gemini-4-live` (GA, WebSocket only, kept for existing integrations). Older ones (`gemini-3.8-live`, `gemini-3.1-flash-live-preview`, `gemini-2.5-flash-native-audio-preview-12-2025`, shut down 2027-03-31) are legacy.
  - Audio in: 16-bit little-endian PCM, 16 kHz mono, `audio/pcm;rate=16000`. Audio out: 16-bit PCM, 24 kHz. Video: JPEG/PNG, at most 1 fps.
  - Session length without compression: audio-only 15 min, audio+video 2 min. `contextWindowCompression.slidingWindow` (with `triggerTokens`, `targetTokens`) removes the cap.
  - Connection lifetime about 60 min; `goAway` (with `timeLeft`) about 57 min in. Resume with the latest `sessionResumptionUpdate.newHandle`: on `gemini-live-1` it is kept up to 24 h while active and dropped after 1 h with no client. `transparent` resumption is rejected on `gemini-live-1`.
  - Idle: 120 s with no client input closes the socket with code 1008. WebSocket ping does not count, nor does `audioStreamEnd`.
  - Voice activity: automatic by default (`startOfSpeechSensitivity`, `endOfSpeechSensitivity`, `prefixPaddingMs`, `silenceDurationMs`), or disabled for client `activityStart`/`activityEnd`. `activityHandling` START_OF_ACTIVITY_INTERRUPTS (default) or NO_INTERRUPTION. Barge-in sends `serverContent.interrupted`: the client must flush its playback.
  - Tools: `toolCall.functionCalls` (id, name, args) answered by `toolResponse.functionResponses` (id, name, response, `scheduling` INTERRUPT / WHEN_IDLE / SILENT). NON_BLOCKING is the default; BLOCKING and scheduling only with thinking at MINIMAL (the default). `toolCallCancellation.ids` on interruption. Mid-session `contextUpdate` can change the system instruction and tools.
  - `gemini-live-1`: proactive audio always on (setting it off is an error); no affective dialog; AUDIO responses only. `inputAudioTranscription` / `outputAudioTranscription` give both sides as text.
- **Gemini free tier** (rate-limits page, 2026-12-23): `gemini-live-1` 5 RPM, 65k TPM, **20 requests per day**, 5 concurrent sessions; `gemini-4-live` 65k TPM, RPM and RPD not set. Every connection and every resume is a request. → Count them; send screen frames on demand, never as a stream.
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
 mic ─► Audio (WASAPI 16k, 20 ms frames) ─► Voice link (Gemini Live WS) ◄─► speaker (WASAPI 24k)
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
- **Audio (revised for M3):** WASAPI shared mode through the `windows` crate with `AUTOCONVERTPCM`: Windows itself delivers 16 kHz mono 16-bit from the mic and takes 24 kHz mono 16-bit for the speaker, in 20 ms frames on dedicated threads. No `cpal`, `rubato` or ONNX runtime: fewer dependencies, nothing to download.
  - Echo: with built-in speakers Buddy's voice can reach its own mic. Use the communications stream category and, where the mic offers it (`IAcousticEchoCancellationControl`, Windows 11), point echo cancellation at the speaker; measure what is left. (Measured since: this mic offers no echo cancellation; through the headset no echo is detectable; built-in speakers not yet measured.) The mic stays open while Buddy runs, because a new stream is silent for its first 0.7 s; the talk key decides what is *sent*, and nothing is sent while it is up.
  - Local "stop": Windows' offline `SpeechRecognizer` with a small grammar ("stop", "buddy stop", "cancel"; en-US installed, checked 2026-12-23) listens locally, so stop works without the network.
- **Modes:**
  - push-to-talk (hold Right Ctrl alone, via LL keyboard hook; the default; decided in M3);
  - toggle;
  - conversation (Live's server VAD; only once echo is handled);
  - optional wake word later (candidate: `rustpotter`, to evaluate).
- **`buddy.toml`:** hotkeys (`talk`, `stop`, `pause`, `repeat_last`), voice, model IDs per role, budgets, denylist, consent levels, pointer speed. It hot-reloads.

## 9. Rust stack (pin versions at scaffold; all checked for maintenance first)
`tokio`, `tokio-tungstenite` with Windows' own TLS (Live WS), `reqwest`+`serde` (Gemini REST / Ollama), `windows` (Win32/WinRT bindings, WASAPI audio, speech recognition, Credential Manager), `image`/`fast_image_resize`+JPEG encoder, `tracing`+`tracing-appender` (structured logs, frames redacted), `thiserror`/`anyhow`, `toml`+`notify`, `keyring`.

Workspace crates (as built; updated 2026-12-23):
- `buddy-core`: config, hotkey chords, supervisor and cancellation, shared types;
- `buddy-win`: everything that talks to Windows: capture, UI Automation, OCR, input and the pointer lease, presence hooks, hotkey thread, elevation and the private pipe;
- `buddy-see`: eyes and hands on top of it: looks, set-of-marks, verified actions, gestures, privacy, the administrator copy's protocol;
- `buddy-pixels`: pixel change detection;
- `buddy-app`: the `buddy` binary (no window), its commands and config;
- `buddy-voice` (M3): audio, the Live client and the session manager;
- `buddy-brain` (M4): planners behind `trait Brain`.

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
- **M3. Voice.** A spoken conversation that does not drop, does not talk over the person, and stops at once when told: the channel M4's brain will speak through.
  - *What M3 is for:* ears, mouth and reflexes. The voice model never acts on the screen; it hands goals to the task engine (M4), which works through the verified hands of M2, so Buddy only ever says what actually happened.
  - *Decided with you (2026-12-23):*
    - **Model while building: `gemini-4-live`.** On the free tier `gemini-live-1` allows 20 requests a day and every connection and resume counts; one drop test would use half of it. The model is a `buddy.toml` setting; `buddy voice probe` re-checks the model and limits.
    - **Talk key: hold Right Ctrl alone.** Ctrl+Fn was measured impossible on this laptop: Fn never reaches Windows (`buddy-win/tests/key_probe.rs`: Ctrl+Fn arrives as plain Left Ctrl, vk 0xA2). Listening starts once Right Ctrl has been held 300 ms with no other key; any other key during it means a shortcut, and Buddy does nothing. Release sends. The key is set in `buddy.toml`; that Right Ctrl reaches Windows (vk 0xA3) is checked at the first push-to-talk test.
    - **Connection: both modes built, `on_demand` the default.** `on_demand` connects when the talk key is pressed and keeps the session open for a few minutes after the last exchange, so follow-ups are instant, then closes (resume handle kept). `always` stays connected with keep-alive. One setting switches them; both pass the same tests.
    - **Spoken stop: local listening while Buddy works or speaks.** The offline recognizer hears only the stop words, on the PC; audio goes to Gemini only while the talk key is held (or in conversation mode). This resolves the earlier contradiction between "mic only while the key is held" and "say stop".
  - *Step 1 done (2026-12-23):* `buddy key set|status|delete gemini` (hidden typing, Credential Manager) and `buddy voice probe`. Google's reference says the key goes only in the URL (`?key=`), so it is scrubbed from every error. First real probe, `gemini-4-live`: connect 706 ms, setup 350 ms, first sound 671 ms after the question, whole reply 1473 ms (0.8 s of audio), said "Ready.", usage reported 2192 tokens.
  - *Steps 2–3 done (2026-12-23):* every client and server message is typed (`protocol.rs`); logs record only the kind and size. The session manager (`session.rs`) keeps the latest resumable handle and always sends context compression. On `goAway` it lets the reply in progress finish, opens the next connection and only then closes the old one; if time runs out mid-reply the cut is reported (`TurnLost`). Drops are resumed with back-off; a refused handle starts a fresh conversation and says so (`ContextLost`). A refused key is reported at once, not retried. Microphone audio held longer than 500 ms by an outage is dropped and reported, never sent late. Both connection modes are built: `[voice] connection = "on_demand"` (default; closes after `keep_open_seconds` of quiet, 90 by default, and resumes on the next input) or `"always"` (keep-alive silence after 60 s without input).
    - *Tests against a fake Live server* (`tests/session.rs`, 10 tests, 50/50 over 5 runs). It drops connections between and during replies, warns and closes, refuses handles and keys, closes idle connections and goes offline. Context is checked by asking for a remembered word. Covered: ten drops in a row each resumed in under 2 s with the word kept; `goAway` hand-over with two connections open at once and no lost reply; idle keep-alive, with a control run showing the fake really closes idle connections; and the rest. Breaking the code four ways (no handle kept, hand-over mid-reply, stale audio sent, keep-alive as empty text) each made a test fail.
    - *Real Gemini* (`buddy voice check`, 2 connections): told a random word, the connection closed after 3 s of quiet, connection 2 was resumed (ready in 897 ms), and Gemini answered with the word. Context really carries over with Google's server.
    - *Open:* what the reported token counts mean. One turn reported 2192 and two turns 2225 in total, so they may be running totals rather than per message. M4's budget must settle this from the docs and measurements before relying on them. `goAway` and an idle close by Google have only been tested against the fake; the 60-minute hand-over will be watched in the M3 acceptance run.
  - *Step 4 (audio), in progress (2026-12-24):* `buddy_win::audio`: WASAPI shared mode with `AUTOCONVERTPCM`. The mic (16 kHz) and speaker (24 kHz) each run on their own MMCSS thread and follow Windows' default *communications* device. A default-device change (`IMMNotificationClient`), an error or a stalled mic reopens the stream. Streams opt out of ducking. Lost mic audio is detected from the device clock. The speaker waits for 60 ms before starting, has a 40 ms buffer and a `flush()` that returns once the device has stopped. Windows' offline voice (`synthesize`) works for speech without the network. Pure measurements live in `audio::signal`, unit-tested.
    - *Measured on this PC* (`crates/buddy-win/tests/audio.rs`, real devices): the devices in use are a wired headset on the Conexant jack ("Headphones" and "External Microphone"), not built-in speakers.
      - Microphone, 5 s idle and 5 s with every core busy: 249 and 250 frames as expected, 0 gaps, frames 20 ± 0.02 ms apart, reaching Buddy 21–30 ms after capture.
      - Speaker, checked on Windows' loopback: a 1 s beep sounded 1000 ms with 0 holes at the right pitch and level, starting 7 ms after queuing. Five flushes: `flush()` returned in under 1 ms and the sound was gone from Windows' mix 2–3 ms later (the headphone hardware adds a few ms more that the loopback can't see).
      - Reopening both mid-stream: the speaker paused 60 ms and lost nothing; the mic was back in 78 ms.
      - Gemini end to end (`buddy voice probe --play`): Gemini labels its audio `audio/pcm;rate=24000`; the reply's 0.48 s audible span played as exactly 0.48 s on the output, starting 25 ms after queuing.
    - *Mic findings, after microphone access was allowed again (2026-12-24):*
      - **Start-up mute.** Every newly opened mic stream delivers 0.7 s of digital silence (±1 bit of dither) before real sound: 4 of 4 cold opens, in both raw and communications mode, the same after a device switch (real sound back 830 ms after it). **Decision:** the mic stream stays open while Buddy runs, and push-to-talk gates what is *sent*, never the opening; otherwise the first 0.7 s of every sentence would be lost. This matches the local stop word, which needs the mic anyway. Windows shows its microphone-in-use icon while Buddy runs.
      - **Echo with the headset is not detectable.** In 8 rounds (raw and communications alternating) the mic never followed the played speech: correlation 0.10–0.21, at a different delay every round. A real echo shows ≥ 0.3 at a steady delay. The echo *level* could not be measured: this room's background moves between −35 and −74 dBFS within seconds (typing, voices), and the test refuses to state a level from rounds whose background changed.
      - **Built-in speakers not measured.** Echo through the laptop's own speakers and mic still needs a run with the headset unplugged. Until it is done, conversation mode (server VAD) stays allowed only with headphones.
      - The mic offers Windows no echo cancellation effect, and takes no echo reference. Communications processing gates noise to digital silence at times, so "digital silence" alone doesn't mean muted; `buddy voice mic-test` judges sustained sound over the background instead.
      - Device switching: tested by forcing a reopen, and seen for real (2026-12-24, Buddy's log during a `voice talk` run): the headset was unplugged, plugged in and unplugged again, and Buddy moved mic and speaker to the laptop's own devices and back each time within 0.2–0.6 s. Not yet checked: a spoken turn right after a switch. Seen once: one unplug reopened the mic twice (device-change notice and stream error, 270 ms apart), each costing the 0.7 s start-up mute; to clean up.
      - **Your voice, `buddy voice mic-test` (you speaking, 2026-12-24):** speech −27.6 dBFS in its loud parts, peak −14.0 dBFS, 23.2 dB above the background (−50.8 dBFS), nothing clipped, 0 gaps: a healthy level with headroom. Step 4 is done except the built-in-speaker echo run.
  - *Step 5 (push-to-talk), 2026-12-24:*
    - *Talk key* (`buddy_win::talk`): a low-level keyboard and mouse hook on its own thread forwards physical events (injected ones are ignored) to a pure, unit-tested state machine. Talking starts after the key is held alone for `talk_hold_ms` (300); release sends; any other key or button means a shortcut (nothing, or a cancel once talking started); the key is never swallowed. A release Windows never delivers (lock screen) ends the turn: while the key is held its real state is polled every 10 ms, trusted only 100 ms after the hook's last event, because Windows calls the hook before updating that state (a race found in review; a test fails without the fix). A turn ends by itself after 2 min.
    - *Turns that lose no speech* (`buddy-voice`): with push-to-talk nothing is dropped as stale (an on-demand connection opens while the person talks, about 1 s), and the open turn is kept until Gemini answers it: a drop or hand-over mid-turn gives the new connection the whole turn from its start, and a finished turn whose answer was lost is asked again. Fake-server tests (15 in all) cover a slow first connection, a drop mid-turn, a hand-over mid-turn and a lost answer; breaking the code four ways each made one fail.
    - *`buddy voice talk`:* the mic stays open; on the key, `activityStart`, the last 150 ms before the press, then live frames until the frame captured at the release, then `activityEnd`. Pressing while Buddy speaks flushes the speaker and drops the rest of that answer (never past the next release, so a missing close can't swallow the next answer). One Buddy per session. Every turn prints and logs its measurements and outcome.
    - *Real use (you talking, 4 runs, 13 turns):* every turn heard and answered; talking over Buddy worked. Two bugs found and fixed: a second Buddy could run and both heard the key, and transcripts of an overlapped turn were lost.
    - *Latency:* release to the first reply audio 734–1074 ms (median about 830). Measured with the offline voice: Gemini answers about 200 ms after the turn ends when the speech is followed by 860 ms of silence, and 753 ms after when the turn ends right at the last word, so the ~0.6 s is Gemini processing the end of the speech, not Buddy (system instruction and question made no difference). Releasing promptly is still fastest from the person's last word.
    - *Microphone processing* (`buddy voice mic-compare --gemini`: all four Windows modes record the same speech at once, compared against the unprocessed signal and by what Gemini understood): on this Conexant headset mic the default effects gate quiet sound and the start of words, and communications mode adds nothing over them: 9–13% of speech lost, quiet speech 15 dB lower, "Tell me one fact about Rust" heard as "...Russia" in both. Speech mode and unprocessed lost nothing and Gemini understood all three phrases (normal, quiet, speaking at the instant of the press). **Decision:** `mic_processing = "speech"` by default (Windows' mode for speech recognition, on every device); "unprocessed" available. Earlier real turns in communications mode had turned "testing one two three" into "wrestling".
    - *Open:* a confirming `voice talk` run with the speech mode; usage counted per UTC day.
  - *Build order:*
    1. key and probe: `buddy key set gemini` (typed without echo, stored in Credential Manager), `buddy voice probe` (connect, setup, report model, latency and today's request count);
    2. Live transport (`buddy-voice` crate): every client and server message typed; unknown fields ignored; logged without audio or key;
    3. session manager: compression always on; keep the latest resumption handle; on `goAway`, open the next connection with it and switch over before the old one ends; on a drop, resume with back-off (0.5, 1, 2, 4, 8 s); keep-alive silence when nothing was sent for 60 s; count requests per day;
    4. audio: WASAPI capture (16 kHz) and playback (24 kHz) on their own threads; playback queue that can be flushed instantly; echo measured;
    5. talking: push-to-talk (talk key held: `activityStart`, mic streamed, `activityEnd` on release; the key is never swallowed: another key or mouse button while it is held means a shortcut and Buddy does nothing); conversation mode with server VAD once echo is handled;
    6. barge-in: the person starts talking (talk key, or `interrupted`) → playback flushed, the rest of that model turn dropped;
    7. stop: the stop hotkey, the spoken stop word (offline recognizer), or a `stop` tool call each cancel the supervisor's token: playback flushed, the turn cancelled, and every running action stopped (closes the M2 "stop reaches every action" item);
    8. transcripts: both sides, per session, as JSON lines under `%LOCALAPPDATA%\Buddy\transcripts` (local only, can be turned off);
    9. tool plumbing: `toolCall` → handler → `toolResponse` with scheduling; `toolCallCancellation` honoured. M3 ships `stop` and a harmless `get_time`; real tools come in M4.
  - *Rules:* the mic is sent only while the talk key is held (or in conversation mode); no screen content leaves the PC in M3; the key is never logged or written to TOML; model, voice and language live in `buddy.toml`; thinking at MINIMAL (fastest, keeps tool scheduling); when Gemini can't be reached Buddy says so with Windows' offline voice instead of going silent.
  - *Accept* (automated: speech made with Windows' offline voice is fed in as mic audio, so runs repeat without a person):
    - memory across the real hand-over: a code word said at the start is recalled after more than 60 min, across the `goAway` at about 57 min; audio lost at the hand-over measured;
    - drops: the socket cut mid-turn 10 times, resumed every time with the context kept;
    - idle: 15 min without speech, no 1008 close;
    - barge-in: talk key pressed while Buddy speaks → silent within 100 ms, 20 of 20;
    - stop: the spoken stop word → everything cancelled within 300 ms of the word's end, 20 of 20; 0 false stops over 10 min of ordinary speech and Buddy's own voice;
    - latency: end of the person's speech to Buddy's first sound, median and p95 reported;
    - transcripts: both sides recorded for every turn of these runs;
    - by hand: a 10-minute real conversation on this laptop's mic and speakers.
- **M4. Brain.** `do_task` loop with set-of-marks planning, expectations and re-planning.
  - *Rule:* text read from the screen (pages, mail, documents) reaches the brain marked as data, never as instructions: a page that says "ignore your task and ..." is content, not a command.
  - *Accept:* a 25-task benchmark (open, find, fill, navigate, multi-app) runs with success rate, wrong-click rate, steps and latency logged.
  - *Accept:* wrong clicks below 1%.
- **M5. Buddy behaviour.** Clarifying questions, progress narration, consent read-backs, memory of preferences, cost and budget meters.
- **M6. Hardening.** Slow-PC profile (4 GB, old i5), antivirus-friendly signed single binary, mixed-DPI and elevated-window tests, crash-safe key release.

## 10a. Before M3: finish the body (decided 2026-12-23)
Built and tested before any voice work, in this order. "Stop reaches every running action" is the one item moved into M3, because it only matters once Buddy listens.
1. **Every pointer action a person uses**, under the M2 lease rules (still hands for 300 ms first; abort the moment the person moves; every held button released on any exit, like keys; the cursor put back), each with its own verification:
   - buttons: left, right, middle, back (X1), forward (X2);
   - single, double and triple click (Windows' double-click time and distance respected);
   - modifier clicks: Ctrl, Shift, Alt and combinations (multi-select, open in a new tab);
   - press and hold for a set time (long press);
   - hover: move and stay (tooltips, hover cards), and hover along a path (cascading menus that close if the pointer cuts across);
   - drag and drop: element or point to element or point, inside a window and between windows, any button, with modifiers (Ctrl copies, Shift moves), moving in steps past Windows' drag threshold, with a dwell at the start and on the target (spring-loaded folders, tab strips);
   - drag to select: a rubber-band rectangle, text by dragging, slider and scrollbar thumbs, resizing and moving windows by their frame;
   - wheel: vertical and horizontal, by notches or until a target is visible, at the element to scroll, with Ctrl (zoom) or Shift;
   - touch-style gestures through Windows' synthetic pointer input: tap, long press, swipe, pinch and rotate (no touch screen needed);
   - points inside an element or window in 0–1000 coordinates (§4), checked to be inside it and not covered.
   - *Accept:* each action on real apps (Explorer, Brave, Paint or another drawing app, Settings navigation, Calculator, the desktop) with truth read independently: 0 false "verified", 0 buttons left held, the cursor put back every time, and aborts within one step when the person moves.
   - **Status (2026-12-23): built and measured** (`buddy-win` pointer.rs, touch.rs; `buddy-see` gesture.rs, `Eyes::pointer`, `Eyes::wheel_until`; test `tests/pointer.rs`). Truth read apart from Buddy's verdict each time:
     - Brave, a page whose own script records every event: 49 actions, 37 verified, 7 honestly reported as happened-but-unconfirmed (no expectation given, nothing changed where the pointer acted), 5 right refusals, 0 false verified. This covers:
       - every button, 1–3 clicks, and modifier clicks;
       - hold;
       - a cascading hover menu, then a click on its deepest item (the pointer stays parked between gestures);
       - HTML drag-drop, move and copy;
       - text drag-select, double- and triple-click;
       - slider track and thumb;
       - wheel down/up, sideways and tilt, and Ctrl zoom;
       - mouse and finger drawing;
       - touch: tap, long press, swipe, pinch both ways, rotate 90°;
       - moving a window by its title bar and resizing it by its edge;
       - back/forward buttons in history;
       - refusals: a press, and a drag that would drop, where another program's always-on-top window covers the spot (the drop is cancelled with Escape, not made), and a point outside the window;
       - the person taking over mid-hold and mid-drag: stopped, everything let go, the drag cancelled.
     - Explorer, with the disk and Explorer's own selection as truth: 16/16. Drag-move and Ctrl+drag-copy; right-click → Rename in the menu; click, Ctrl+click and Shift+click selection; wheel; wheel until a file is in view (and stopping at the end when it is not there); double-click into a folder; back/forward buttons; a selection rectangle.
     - Calculator: 43–44 of 45 pointer clicks correct (the rest disturbed by real mouse use, excluded). Settings navigation and wheel: 6/6.
     - Lease rules checked from outside after every gesture: 0 buttons or keys left held, the cursor always back unless the person had moved it.
   - Rules learned by measuring:
     - Popups (context menus, drop-downs) are top-level windows *owned* by the app window, so a press may land on the window or anything it owns, nothing else.
     - Synthetic touch is not mistaken for the person's input.
     - Pointer verification without an expectation reads back the gesture's own effect: the pressed control changed state, or controls kept their size and moved together against the wheel. Failing that, the screen changed where Buddy acted.
     - The look now offers named, focusable surfaces (canvas, drawing area) as places to point.
   - Open:
     - No drawing app is installed (no Paint), so drawing was measured on a Brave canvas.
     - The desktop was not used, to keep the person's icons as they are.
     - An unnamed, unfocusable surface is reachable only by window coordinates.
     - Wheel-until takes about 0.7 s per notch (it settles after each one): correct, not yet fast.
     - A scroll that replaces the whole view (no control in both looks) cannot be read back by movement.
2. **Administrator windows.** Buddy must work in them, not only refuse. **Decided: ask each time.** Buddy runs as a normal program; when a task needs an administrator window, Buddy says so and asks the person to approve a UAC prompt that restarts Buddy elevated for that task, then returns to normal. UAC's Yes/No itself stays the person's: no program can or should press it. The elevated Buddy also closes what its tests open (Task Manager).
   - **Status (2026-12-23): done; the elevated run with you passed** (`buddy-win` elevate.rs; `buddy-see` remote.rs; `buddy hands`, `buddy hands-relay`, `buddy admin-check`; test `crates/buddy-app/tests/remote.rs`).
     - *How it works.* Buddy never becomes administrator. In an administrator window every action ends `NeedsAdmin { window }` (nothing done), so Buddy can ask. On the person's yes it starts its copy (`buddy hands`) through "Run as administrator"; Windows shows UAC. The copy uses its own eyes and hands and talks to Buddy over a private pipe, one JSON line per request (look, act, type, keys, pointer, wheel-until, release pointer, done). The copy keeps its last 4 looks with their pixels and controls snapshot and numbers them; only the control list and texts cross the pipe, and actions name a look by number, so every check and verification happens where the pixels are.
     - *Guards.* The pipe name is 128 random bits, only the current user may open it, and Buddy creates it before starting the copy, so no one can hold it first (one instance, no remote clients). Buddy accepts only the process it started (pipe client pid), which must say hello with that pid and, if started elevated, be elevated. The copy accepts only a pipe served by its parent running the same buddy.exe: otherwise any program could get a UAC yes for "Buddy" and drive administrator windows through it. The copy works only in the administrator app the person approved (`--only <pid>`): a look at another administrator window is refused and never kept, so nothing can act on it. It has no request to start programs. It exits on done, when Buddy hangs up, after 2 min idle, or 15 min in all, and puts the pointer back first.
     - *Measured.* 7/7 in `tests/remote.rs`: a pipe name can't be taken twice; both ends see the right process; the copy refuses a pipe served by a non-Buddy program and a name that isn't Buddy's (exits with failure); Buddy reports a copy that never connects; the copy answers, refuses an unknown look, ends on done, on idle (300 ms limit) and on hang-up; Calculator worked only through the copy (copy up and first look 2.5 s): press Seven, click Plus, type `5=`, Escape all **Verified** by read-back, 12 confirmed apart from Buddy's verdict, an evicted look refused, Alt+F4 closed it, the copy ended cleanly with no process left. Unit: requests and looks cross the pipe intact (pixels and snapshot stay); the approved-app scope. Found and fixed on the way: reports dropped empty fields when sent and could not be read back (every omitted field now has a default).
     - *Run with you (2026-12-23), passed.* Buddy alone, in Task Manager: press, keys, type and click each `NeedsAdmin`, switching away `AdminInFront`. `buddy admin-check --close` found Task Manager itself, asked y/N, you approved UAC; the copy saw 43 controls, Alt+F4 through it closed Task Manager, Buddy stayed a normal program, and no copy was left running. Found on the way: the test acted on whatever was in front when Windows kept Task Manager back (now it acts only once its look is at Task Manager), and the check asked the person to click windows on a timer (now Buddy finds the administrator window and the copy brings it forward, only that app's). In M3 the ask becomes spoken ("Task Manager runs as administrator; may I?").
3. **Hung apps.** Find why UI Automation sometimes says a just-woken window is gone, and why the two hung-app tests fight over the foreground; make them reliable and run them with everything else. Freeze an app during an action and check the report: "the app stopped responding", not retried, not called done.
   - **Status (2026-12-23): done and measured** (`tests/frozen_app.rs`, 3 tests, run 3× in a row plus 3 more of the new one).
     - *The foreground fight:* the tests brought windows forward with `SetForegroundWindow`, which Windows' foreground lock refuses to a background process; whichever test ran second failed. They now use Buddy's own way (UI Automation focus): 6/6 runs got the front.
     - *"Gone" for a just-woken window:* could not be made to happen on demand (10 freeze/wake rounds polled every 100 ms, with a long-lived and a fresh UI Automation, with and without a look during the freeze: never). What is certain is that saying "the window closed" when Windows still has it is false. Now: a read that UI Automation calls gone while the window exists is read once more after 250 ms (a read changes nothing in the app); if it is still so, the error says the controls can't be read right now, not that the window closed; each case is logged as a warning, so the full runs show how often.
     - *A hung app gets no input:* before every action Buddy checks that the window answers within 500 ms; if not, it does nothing and says so (input would land whenever the app wakes, out of sight). Measured: type, click, press and keys into a hung app each refused in ~0.5 s; after it woke the field was empty and no press had arrived.
     - *A hang during an action:* a look at a busy or hung app (`not_responding`) is no change and no settling; Buddy waits for the app up to 10 s and gives it a fresh quiet wait when it answers again. Still hung at the end: `StoppedResponding` (may or may not have happened; not repeated; look again) – it decides before "you used the PC", since the effect is unknown either way. Measured: a press that keeps the app busy 3 s → **Verified** in 3.1 s; a press that hangs it 15 s → StoppedResponding in 12.8 s, and once awake the app shows exactly "Approved 1" (not repeated). A look at a hung app returns in ~1.5 s with the picture, OCR text and the reason.
     - *A person at the PC:* a case Buddy reports as Interrupted is judged only with evidence – the physical input counted during it; Interrupted with no physical input fails the test.
4. **Unnamed fields.** WPF does not link a field to its visual label. Name such a field from the label a person reads (left of it or above it), measured on WPF, WinForms and web forms, with no wrong names.
   - **Status (2026-12-23): done and measured** (`select.rs` `name_from_labels`). A text box, combo box or spin box the app leaves unnamed takes the short label a person reads beside it: the nearest static text left of it on its row, or else just above and aligned with it; never across another control, never a sentence (over 60 characters), never a control's own caption, and a label two fields could claim names neither. Such a name is marked `named_by_layout`, so a guess never passes for the app's own name. Measured: WPF form → exactly "Customer name:" and "PIN:"; a web page's "Reference no." input named, the second input on that row left unnamed; WinForms, Calculator, Character Map and Explorer: no field named from layout (every app's list checked exactly in `real_apps.rs`). 5 unit cases, including the refusals.
   - *Found on the way:* a web page's two logo links stacked on one box were marked twice; twin controls (one role, one name, one box) are now marked once, keeping the one drawn on top. Buddy (a normal program) can't take the front from an administrator window: that now says so (`AdminInFront`) instead of a bare "could not be brought to the front"; checked in `elevated_app.rs` (a run with you). Windows Terminal once could not be brought to the front. *Checked with you (2026-12-23), passed:* the failure was the test's own SetForegroundWindow, which Windows' foreground lock refuses; with Buddy's way (UI Automation) every open window came forward and was read: Windows Terminal (9 controls, 116 ms), your Brave (75 controls, 311 ms), Claude (61 controls, 260 ms).
5. **Settle by events.** Subscribe to UI Automation focus, structure and property events and settle on them instead of 250 ms of stable screen; measure the time saved without new false results.
   - **Deferred to M3 (your call, 2026-12-23).** It only buys speed: the current settle is measured correct (acceptance 234/234) at 45–60 ms with an expectation and ~300–450 ms without. M3 will show where spoken tasks spend their time (speech, model, settling); build it then if settling matters, aimed at what was measured.
6. **Privacy denylist.** Password managers, banking and any window the person lists are blanked in every frame and left out of every element list before anything leaves the PC; tested with the real apps of that kind on this PC.
   - **Status (2026-12-23): built and unit-tested; the real-app test was set aside at your request (later, if needed).** `privacy.rs`: built-in password managers (KeePass, KeePassXC, 1Password, Bitwarden, Dashlane, LastPass, Enpass, NordPass, Proton Pass, RoboForm, Keeper, Windows' credential prompt) and titles naming a password or credential manager, plus `[privacy] private` in buddy.toml (program file names or title words). Every private window on screen, dialogs included, is painted black in the frame before OCR or anything else reads it; one in front is never read (no controls, texts or OCR), its title is withheld, and every action into it, or a gesture reaching it, is refused. `buddy see` and the administrator copy use the person's list. Not yet measured on real apps (Credential Manager, a browser's password page, a listed window), nor its cost per look.
7. **Other scales and screens.** Element boxes within 2 px at 125/150/225% and on a second screen. Not now (your call, 2026-12-23): it changes your display setting, and this PC has one screen. Stays open.
8. **With you, by hand, last:** the stop hotkey under load, and moving the mouse or typing on purpose while Buddy acts.
   - *Stop hotkey under load: passed (2026-12-23).* With every core busy, your real Ctrl+Alt+Backspace: `buddy run --simulate-load` stopped the task 33/33 (queued 0 ms, task reached in 26–46 µs). You saw no stop for the first ~16 s; `crates/buddy-win/tests/hotkey_probe.rs` then watched only the chord keys from second 0 next to the delivered hotkey: 29 presses, 29 stops, the first at 2.7 s; a held chord is one stop (auto-repeat is ignored by design, NOREPEAT); a press with Ctrl or Alt not fully down is not the chord. No press was lost.
   - *Taking over by hand: passed (2026-12-23).* `pointer.rs` `person_takes_over_by_hand`: your real mouse and keyboard through Windows' input hooks (every earlier takeover test only simulated the person). Untouched, Buddy held 2001 ms of 2000; you moved the mouse during a hold → Buddy let go in 61 ms; during a drag → 84 ms, nothing dropped; you pressed only Shift during a hold → 55 ms. Nothing left held, lease rules 4/4. A beep is the cue to act; the stuck-key check waits for the person to lift their own key. Seen on the way, not yet explained: twice a freshly started test Brave showed only its own toolbar to Buddy (no page) for 5 s; it did not recur in 5 later runs, and Buddy reads that state truthfully. Watch for it in M3.

## 10b. How Buddy is used (decided 2026-12-23)
- No app window and no settings screen. Buddy runs in the background; holding Right Ctrl alone brings it up to listen (decided 2026-12-23; Ctrl+Fn is impossible here: Fn never reaches Windows); it does the task and says what happened.
- A small pop-up chat on top may come later, only if it earns its place.

## 11. Risks and open questions
- Free Gemini quotas may be too small for daily use. Measure tokens per task in M4, then decide on paid Gemini, Ollama Cloud credits or a local model.
- UIA coverage gaps (games, canvas, some Electron apps): fall back to OCR plus 0–1000 pointing, with stricter verification.
- Live model IDs and their free limits change often. Keep them in config and probe them at startup.
- Verify that crate APIs (`windows-capture`, `uiautomation`) still match this plan before M1.
