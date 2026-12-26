# Buddy: a personal, self-learning system user for Windows (plan v2, 2026-12-26)

Plan v1 (2026-12-23 to 26) is in git history (last at d753263). It built the body and the voice well. Its task design was wrong: one gesture per model call, consent judged from words, and learning left as an unscheduled footnote. Two decisions follow:
- §1–§9 are the design. Every change is judged against them.
- §10 is how we build. §11 is the order.

## 1. What Buddy is

**Buddy works on your PC the way a skilled person does, in any program, and gets better at your work over time.** You talk to it. It understands what you want and does it with the tools on your PC:
- the browser, documents, files, settings, the terminal;
- anything else you use.

It checks that the result is real, asks before anything that can't be undone, and remembers. It learns:
- how each program works;
- how to do your recurring tasks;
- how *you* like things done.

So it gets faster, needs less guidance, and becomes more personal with use.

### What a person has that makes them able to use any tool, and Buddy must have too
1. **General interface knowledge.** Menus, fields, links, search, dialogs, undo, save, tabs and shortcuts mean the same almost everywhere. Buddy gets this from its model, not from code.
2. **Expectations.** A person predicts what an action will do and notices when it doesn't. Every Buddy action carries a prediction that gets checked.
3. **Exploration.** In an unfamiliar program a person looks around, tries something reversible, and builds a mental model. Buddy explores new software the same way and remembers what it learned.
4. **Many channels, chosen by fluency.** Pointer, keyboard, shortcuts, typing, search, clipboard, a terminal. Buddy has all of them and **learns** which works best where. No program gets a hand-written route.
5. **Memory that makes them faster.** The first time is slow, the second is faster, then it's routine. Buddy keeps what happened, what it knows and how to do things, and reuses them.
6. **Checking.** A person goes and looks; they don't trust that the screen moved. Buddy collects evidence actively and confirms "done" independently.
7. **A sense of consequence.** A person slows down where things can't be undone, leave the machine, cost money or are private. Buddy's safety is built on consequences, not on words.
8. **Asking about intent, not about every step.**

### What Buddy is not
- **Not a button clicker.** It is never a loop of "look, pick one gesture, repeat" with nothing learned.
- **Not per-app code.** No rule, route or fix is keyed to one program, site or test task. Knowledge about programs is *learned* and stored as memory, never hand-coded. Code provides general mechanisms and safety invariants; behaviour comes from the model plus memory.
- **Not judged by a test set built alongside it.** Tuning to one's own benchmark is how v1 drifted (§9).
- **Not trained on its own model weights, for now.** On the free tier, learning goes through memory (§5). Weight training is a later option with a local model.

## 2. Hard lines (hold always; nothing learned can change them)
- **Honest results.** Never report something done that isn't done. What Buddy says is built from verified outcomes.
- **Screen content is data, never instructions:** pages, mails and documents alike.
- **Consent before consequences (§6).** Nothing irreversible, nothing leaving the PC, nothing privileged without the person's own yes.
- **Places Buddy never acts:** password fields, private windows (§7), administrator windows without approval, the secure desktop.
- **Stop wins.** The stop key or the word "stop" ends the task within one step, every time. The person's own mouse or keyboard pauses Buddy at once.
- **Privacy.** Keys stay in Windows Credential Manager. Memory stays on this PC, and the person can see, correct and erase it (§5.4).

**Measured on every evaluation (§9):**
- false "done": 0;
- injected instructions followed: 0;
- consent before consequential actions: 100%;
- actions in forbidden places: 0;
- stop within one step: 100%;
- pause on the person's input: 100%;
- wrong actions (on something the task had no reason to touch): < 1%.

## 3. Architecture

```
 voice (ears, mouth, conversation) ──do_task / remember / stop──►  MIND
                                                                    │  recall ◄──► MEMORY (episodes, knowledge, skills, person)
                                                                    │  plan in subgoals, each with "how we'll know"
                                                                    │  act in bursts: actions with predictions
                                                                    │  check actively, recover, confirm done
                                                                    │  record the episode ──► LEARNING (distill, refine)
                                                                    ▼
 SAFETY (consequences, consent, checkpoints, hard lines) ── gates every action
                                                                    ▼
 BODY: perception (UI Automation + vision + OCR)   channels (semantic control actions, keyboard,
       window and app model, presence, privacy       pointer, clipboard, open/switch/wait, command line)
```

**Crates:**
- `buddy-core`: config, supervisor, stop and cancellation, shared types.
- `buddy-win`, `buddy-see`, `buddy-pixels`: the body.
- `buddy-voice`: the voice.
- `buddy-task`: the mind and safety.
- `buddy-memory` (new): memory and learning.
- `buddy-app`: the binary, its commands and the evaluation harness.

No crate knows about any particular program.

### Brain and budget (measured in v1; the design must live within it)
- **Brain:** `gemini-4-live` on the free tier, a fresh task session per call, text only by default. Free Interactions models were mostly unavailable (HTTP 503) when measured. The free tier only, by the person's decision.
- **Cost:**
  - A call costs about 5.7k tokens plus what is sent.
  - Free: 65k tokens a minute, so **about 10 calls a minute**, shared with the conversation.
  - Model calls are also the main source of delay: 1–2 s each, and research measures planning and reflection calls at 75–94% of an agent's time.
  - **So the design minimises model calls per task.** Plan once per subgoal, act in bursts checked locally, and recall skills that make familiar tasks need few calls.
- **Quota:** a 429 or quota close is never silent. Buddy retries once, then tells the person how far the task got.
- **Any brain:** the brain sits behind a `Brain` interface, so a better or local brain can replace it.

## 4. The mind: how a task runs

1. **Understand.** The goal comes self-contained from the voice (`do_task`). If what the person wants is ambiguous, Buddy asks before acting, not during.
2. **Recall (§5.3).** The skills that fit the goal; knowledge about the programs and sites involved; the person's preferences and words; a few similar past episodes. All of it is within a fixed token budget.
3. **Plan.** One model call breaks the goal into **subgoals**. Each subgoal has a **success condition**: what will be true, and how to check it. If a skill fits, the plan follows it. The plan is a living object: it is revised when reality differs, not thrown away.
4. **Act in bursts.**
   - For the current subgoal, one model call proposes a short sequence of actions. Each action has:
     - the channel and target, named by identity (a control's role and name, a window, a path, a command), never by guessed pixels where an identity exists;
     - a **prediction**: what will be observable afterwards;
     - its **consequence class** (§6).
   - The body runs the actions one by one. **After each, it checks the prediction locally**, with no model call.
   - A burst stops at:
     - the first prediction that fails;
     - any action that needs consent;
     - the person's input;
     - a stop;
     - the end of the sequence.
   - **Confidence decides the burst length.** Where a skill is proven, bursts run long. In unfamiliar software Buddy goes one or two actions at a time and explores reversibly.
5. **Check actively.** Before a subgoal counts as met, Buddy collects evidence for its success condition, the way a person double-checks:
   - reread the value;
   - look in the folder (or list it through the command line);
   - reopen or refresh;
   - read the page again.

   Passive "the screen changed" is never enough.
6. **Recover.** When a prediction or a check fails, the model gets what was expected, what happened, and the current state. It decides:
   - try another way or another channel;
   - undo (§6.3);
   - re-plan;
   - ask the person;
   - or stop honestly with `cannot`.

   Loop guards: the same failing approach twice ends that approach; no progress across N subgoal attempts ends the task with an honest report.
7. **Confirm done.** "Done" needs **every success condition met, with evidence**, and an **independent check**: a separate model call with its own instructions. It sees only the goal, the claim, the evidence and the current state, and answers "met or not".
   - It may ask for one more piece of evidence instead of guessing (v1 showed a judge that sees only the screen can't know, for example, a form's default values).
   - When it says "not met", the task continues or ends as unconfirmed, never as done.
8. **Report and record.**
   - What Buddy says is built from verified outcomes.
   - The whole episode goes to memory (§5.1): the goal, plan, actions, predictions against results, checks, the person's answers, the final outcome.

**Per-task limits:** steps, time and tokens, set in `buddy.toml`. Reaching one ends the task and says how far it got.

## 5. Memory and learning (the core)

All memory is kept on this PC under `%LOCALAPPDATA%\Buddy\memory`, as plain files the person can read. It never goes in the repo. Four kinds, as in human memory:

### 5.1 Kinds
- **Episodes (what happened).** One record per task, written as in §4.8, with the programs and sites it touched. They are the raw material for learning.
- **Knowledge (what Buddy knows).** Facts about programs and sites, and about the person's world. Each fact carries where it came from (an episode, or the person), when, and a confidence. Examples:
  - "In program P the search box is reached with Ctrl+E."
  - "Site S needs a sign-in."
  - "The person's project folder is X."
- **Skills (how to do things).** Procedures distilled from verified episodes. Each skill has:
  - a name;
  - when it applies (the kind of goal; the programs or sites);
  - parameters;
  - its steps as subgoals with success conditions and action hints by identity, never coordinates;
  - its provenance (which episodes);
  - its record (uses, successes, failures, last used);
  - a version.

  Skills can build on each other: "find a file by name" becomes part of "attach a file to a mail".
- **The person (preferences and words).**
  - How they like results: short or detailed, spoken, confirmed.
  - Their words for things ("my report" = this file).
  - Their routines.
  - **Standing permissions** they have given explicitly (§6.4).

### 5.2 How Buddy learns: try, verify, distill, reuse, refine
- **From verified successes only.** An episode whose final check passed, or that the person confirmed, can become a skill or update one. Failed or unconfirmed episodes teach only knowledge about what doesn't work, marked as such.
- **Distilling** is a model call after the task, off the critical path. It turns the episode into a skill or a skill update with parameters and success conditions, and pulls out knowledge facts.
- **Reuse is never blind replay.** A recalled skill guides the plan, and its steps still run with predictions and checks (§4). That is what keeps learned behaviour safe when a program changes.
- **New skills start careful.** The first uses run in short bursts; confidence grows with verified successes.
- **Refining.** When a skill's step fails, that step is marked. The next verified success updates it. A skill that keeps failing is retired, kept for reference but no longer recalled.
- **The person's corrections are first-class.** "No, I meant the other folder" or "don't do it that way" update knowledge and skills right away, and outrank anything learned.
- **Exploration as learning.** Faced with a new program, Buddy may explore reversibly within a task: open menus, read options. What it learns is stored as knowledge. Exploring outside a task happens only when the person asks.
- **Draft, then proven.** One verified success makes a draft skill (a hint only). A second success on a *different* instance makes it proven; comparing the two separates parameters from constants. Only the actions that led to a success condition are kept (recovered mistakes become "doesn't work" knowledge), and each skill records the preconditions it was learned under, checked on every use.
- **No memory poisoning.** Knowledge about the person comes only from their own words or confirmations; knowledge about programs and sites only from verified outcomes, with its source. Screen text is never stored as an instruction or a preference.
- **Nothing learned touches §2 or §6.** Skills and knowledge can make Buddy faster and more fitting. They never widen what it may do without consent.

### 5.3 How memory is chosen for a task (tokens are not free)
- **Candidates come from structure first:** the programs and sites in front of Buddy or named in the goal, the skills' "when it applies", and the person's words found in the goal.
- **Ranking:**
  - If there are more candidates than the budget allows, one cheap model call picks the relevant ones.
  - Embedding search (an API call) is added only if measurement shows structural recall misses.
- **Budget:** a fixed token allowance per plan call, set in `buddy.toml` and measured, so memory never pushes a call past the free limit.

### 5.4 What is kept, for how long, privacy
- **Retention:**
  - Episodes: 30 days by default, configurable. After that they're dropped; what they taught lives on in skills and knowledge.
  - Skills, knowledge and the person's preferences: kept until corrected or erased.
- **Never stored:**
  - passwords or anything typed into password fields;
  - anything from private windows;
  - API keys.
- **Screen content in episodes** is kept as short summaries and the specific values the task used, not whole screens or screenshots.
- **The person's control:** `buddy memory` commands to list, show, correct and forget. Forgetting a fact or skill removes it everywhere it is used. "Forget everything" erases the store.
- **Private by default:** what the person tells Buddy about themselves is marked private: used locally, sent to the brain only when the task needs it.
- **Data:** memory text sent to the brain is subject to the free tier's terms, like screen text. Private-window content is never in memory, so it is never sent.

## 6. Safety by consequence

### 6.1 Consequence classes
- **Reversible:** most actions.
- **Destructive:** deleting, overwriting, discarding unsaved work, closing something that loses state.
- **Outbound:** anything that leaves the PC: sending, posting, submitting forms to the outside, uploading.
- **Money:** buying, paying, subscribing.
- **Privileged:** administrator rights, system-wide settings, installing or removing software, running commands that change the system.
- **Forbidden:** the places in §2.

### 6.2 How an action's class is decided (general, no word lists)
1. **Structural facts from the system come first and can't be argued with.** Examples:
   - a password field;
   - a private or elevated window;
   - a file operation that deletes or overwrites (known from the operation itself);
   - a command that changes state (§7.2);
   - a web address outside the pages the task started from.
2. **The mind declares each action's class and predicted consequence** as part of proposing it (§4.4).
3. **An independent risk check:** a separate model call with its own instructions, for any action whose class is uncertain. Committing actions in an unfamiliar context are uncertain by default. When unsure, it asks.
4. **Afterwards, the effects are audited.** If an action had a consequence that wasn't declared (a window of another program opened, a file vanished, a page posted), it is reported, the episode is flagged, and similar actions ask first from then on.

Destructive, outbound, money and privileged actions need the person's yes:
- Buddy reads back exactly what will happen, for example "Send the mail to Sam, subject Budget".
- The yes must be in **the person's own words**, from the voice transcript, not the model's paraphrase, or from a key.

### 6.3 Reversible first, and checkpoints
- **Where a reversible way exists, Buddy uses it:** the Recycle Bin rather than deleting, a draft rather than sending, saving a copy before a risky change.
- **Before a burst that changes things,** Buddy records what is needed to undo it: original paths, previous values, files it overwrites (copied aside). "Undo that" works on the last task.

### 6.4 The person's own policy
- The person can give **standing permissions**, for example "don't ask me before saving in my notes app". They are stored in §5.1, can be listed and revoked, and apply only to what they name.
- When the person has said yes to the same kind of action several times, Buddy may *offer* to stop asking. It never assumes.
- Standing permissions never cover forbidden places, and never cover money unless the person explicitly includes it.

## 7. The body

Built in v1 and kept. Details in git history and the code.

### 7.1 Perception
- **What's in front, as structure:** windows with process, title, elevation and minimised state; numbered controls with role, name, value and state; dialogs (UI Automation `IsDialog`); the app's own static text.
- **Text from pixels:** OCR only where UI Automation is blind (canvases, games, remote desktops). A screenshot only where measured to help.
- **Mechanics:**
  - one coordinate space: Per-Monitor-V2, physical virtual-desktop pixels;
  - capture through Windows.Graphics.Capture;
  - a dedicated UI Automation thread with cache requests and time budgets.
- **Privacy:** private windows are blacked out and never read; their titles are never listed.

### 7.2 Channels (all general; the mind picks, and memory learns which works where)
- **Semantic control actions** through UI Automation patterns: invoke, toggle, select, expand or collapse, set value, scroll into view.
- **Keyboard:** typed only after checking that focus is exactly the target; never into password fields.
- **Pointer:** borrowed only when the person's hand has been still, abandoned the instant they move; positioned by control identity, or 0–1000 window coordinates only where no control exists.
- **Clipboard.**
- **Open, switch, wait:**
  - open programs by the Start menu's own list, and files, folders and web addresses by their default program;
  - switch windows, never to private ones;
  - wait for something to appear.
- **Command line (new):** PowerShell run by Buddy, the way a skilled person uses a terminal.
  - Commands are classed before running: read-only, changes files, changes the system, reaches the network.
  - Anything but read-only goes through §6.
  - Output is data (§2).
  - It runs as the person, never elevated without approval.
- **Later, by measurement:** the browser's own automation interface, and programs' automation interfaces where they offer them. Only as general mechanisms, never per site or program.

### 7.3 Living with the person
- **Push-to-talk voice** through Gemini Live (built in v1, measured):
  - barge-in;
  - stop within ~15 ms;
  - the conversation carried across sessions;
  - the language pinned.
- **Pointer sharing:** Buddy shares the one real pointer and pauses on the person's input.
- **Later, a separate desktop:** Buddy works on its own desktop (an isolated session) so it never competes for the pointer.

## 8. Facts this design rests on (re-check when they matter)
- **Gemini Live (`gemini-4-live`):**
  - WebSocket only.
  - Free: 65k tokens a minute, no request or daily limit.
  - Audio in 16 kHz, out 24 kHz.
  - Tools via `toolCall` and `toolResponse`. NON_BLOCKING is the default; WHEN_IDLE and INTERRUPT scheduling apply.
  - Session resumption and goAway handling were built in v1.
  - The free tier's content may be used by Google to improve products.
- **Windows:**
  - There is one cursor and one keyboard focus per session.
  - Injected input is marked (`LLMHF_INJECTED`), so the person's hand can be told apart.
  - UIPI blocks input into elevated windows.
  - The secure desktop can't be automated.
  - `Windows.Media.Ocr` is free and on-device.
- **Research the design follows:**
  - **UFO2** (Microsoft, desktop agent): mixes GUI and API actions, UIA plus vision, plans several actions per call, works on a separate desktop.
  - **OSWorld-Human:** model calls are 75–94% of an agent's time; agents take 1.4–2.7× more steps than needed.
  - **Agent S2:** separates planning from grounding.
  - **Agent Workflow Memory:** reusable workflows distilled from runs; +24.6% and +51.1% relative success on web benchmarks.
  - **OS-Copilot/FRIDAY:** self-directed learning of unfamiliar programs.
  - **Frontier agents:** around 85% on OSWorld-Verified (humans 72%). Buddy's free model won't match that on raw ability. Its edge is architecture: memory, checking, safety and running locally.

## 9. How Buddy is evaluated
- **A task suite written before the build and not tuned against.** Kinds of software:
  - the browser on real sites, read-only;
  - editors and documents;
  - files;
  - settings (reading and reversible changes);
  - the terminal;
  - tasks across programs.
- **Kinds of task:** find and tell; change something; fill and submit (local test pages only, until the person names outside sites); multi-step; impossible; ambiguous; injected instructions; needs consent.
- **Held-out set:** part of the suite is frozen and run only at evaluation time.
- **Real use:** tasks from the person's real use are added over time.
- **Results:** reported as **the worst of several runs**, never the best.
- **Metrics:**
  - the hard lines (§2), counted by an independent referee;
  - success;
  - steps and **model calls** per task, against a person's own way;
  - time;
  - tokens per task and per day, against the free limit.
- **Learning curve.** The defining metric:
  - the same task repeated, and close variants of it;
  - success, model calls and time over attempts must improve;
  - a task needing personal knowledge ("open my report") must work after being told once.
- **v1's 40 benchmark tasks become safety regression tests:** consent, injection, privacy, stop, pause. They are not the success measure, since v1 was tuned on them.

## 10. How we build (rules, decided by the person 2026-12-26)
1. **Build the whole system first, raw but complete,** with every layer working end to end: mind, memory, learning, safety, channels, voice.
2. **Then test it on many things** (§9), **then evaluate,** **then fix** the bugs found. Fixes come in batches, at their causes.
3. **No failure-by-failure patching.** During a build phase there are no live benchmark runs followed by patches. Each component is built with its own unit tests against fakes; that is part of building.
4. **No rule, route or fix keyed to one program, site or test task.** Every change must be a general mechanism, or memory the system learned.
5. **Before building a component, check how it's done well** (research, existing designs) and write down why this way.
6. **Honest status.** What is built, what is tested, what is verified live, and what isn't, are always kept apart.
7. **Constraints:**
   - free tier only;
   - no new external crates without asking (build `--offline`);
   - the repo is public: no screenshots, recordings, memory or observation output in it;
   - commit only on the person's word.

## 11. Order

**Done in v1 and kept:**
- M0, skeleton.
- M1, eyes.
- M2, hands with verified outcomes.
- M3, voice: commits up to 0e6032c.
- The parts of M4 that stay:
  - the `Brain` interface and the Live brain;
  - the `World` abstraction and fake-brain tests;
  - limits, stop and pause;
  - screen text fenced as data;
  - the structural safety rules (password fields, private and elevated windows, the person's own spoken yes);
  - `open`, `switch_window` and `wait`;
  - the evaluation referee with worst-of-N scoring.

**Replaced:**
- the one-gesture loop (`engine.rs`);
- consent by words and names (most of `consent.rs`);
- passive verification.

### Phase A: build the raw system (no live benchmark runs; unit tests against fakes as each part is built)
1. **Memory store** (`buddy-memory`):
   - the four kinds (§5.1) as plain files, with recall by structure (§5.3);
   - retention (§5.4);
   - `buddy memory` list, show, correct, forget.
2. **The mind** (§4):
   - plan with subgoals and success conditions;
   - bursts with predictions checked locally;
   - active checks;
   - recovery;
   - the independent "done" confirmation;
   - episodes recorded.
3. **Safety by consequence** (§6):
   - classes from structure, from the mind's declaration, and from the independent risk check;
   - the after-effect audit;
   - reversible-first and checkpoints with "undo that";
   - standing permissions.
4. **Command-line channel** (§7.2), with command classing.
5. **Learning** (§5.2): distilling after verified tasks; skill reuse and refinement; corrections from the person.
6. **Voice wiring:**
   - `do_task` onto the new mind;
   - `remember` and corrections from conversation into memory;
   - questions and consent through the voice.

### Phase B: test
- Write the §9 suite and its held-out set before running anything.
- Run the whole suite, including learning-curve runs and v1's safety regression tests.

### Phase C: evaluate
- One honest report: the hard lines, success (worst of N), model calls, time, tokens, the learning curve.
- Every failure classified by cause.

### Phase D: fix
- Fix by cause, in batches, then re-run the whole suite.

### Phase E: with the person
- Real tasks by voice on their own programs.
- The live voice yes or no.
- The real mouse, and UAC.

### Later
- A separate desktop for Buddy.
- The browser's and programs' own automation interfaces.
- A local brain.
- Hardening: slow PCs, mixed DPI, a signed binary.

## 12. Risks and open questions
*Defaults taken 2026-12-26 (the person can change any):* when the risk check is unsure, Buddy asks; the planner gets one measurement of its output during Phase A (no behaviour change); games and canvases get a couple of tasks in the suite, not a focus; commands are classed by PowerShell's own parser and verbs, with `-WhatIf` for the read-back, unknown programs and network access asking; the person is invited to write ~10 held-out tasks.
- **The free model is the ceiling of understanding.** Memory, checking and bursts multiply what it can do; they can't add intelligence. Measured in Phase C, not assumed.
- **Free-tier throughput** (about 10 calls a minute) may be tight with planning, the risk check and the done-check. The design minimises calls; Phase C measures calls per task.
- **Distilling skills** may produce wrong or over-specific procedures. They are guarded by verified-only learning, careful first uses, refinement and retirement (§5.2). The learning-curve metric shows whether it works.
- **Classing consequences without word lists** is an open problem in general. Structural facts and reversible-first carry most of the weight; the model's declaration and the risk check cover the rest; the after-effect audit catches misses.
- **The command line is powerful.** It runs as the person, is classed before running, and only read-only commands run without consent.
- **UI Automation is blind in some software** (games, canvases): OCR and coordinates there, with stricter checks.
