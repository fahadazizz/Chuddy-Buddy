//! Each memory rule (PLAN.md §5), against a store in a fresh temporary folder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use buddy_memory::{
    Ending, Memory, MemoryError, NewEpisode, NewFact, NewSkill, Recall, SkillStatus, SkillStep,
    Source, Subject, Use,
};

fn dir() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "buddy-memory-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn episode(m: &mut Memory, goal: &str, ending: Ending) -> String {
    m.record_episode(NewEpisode {
        goal: goal.into(),
        programs: vec!["notepad.exe".into()],
        sites: vec![],
        plan: vec!["open the file".into()],
        steps: vec![],
        person: vec![],
        ending,
        summary: "s".into(),
        skills: vec![],
    })
    .unwrap()
}

fn fact(about: Subject, text: &str, source: Source, private: bool) -> NewFact {
    NewFact {
        about,
        text: text.into(),
        source,
        private,
        doesnt_work: false,
    }
}

fn skill(ep: &str, instance: &str) -> NewSkill {
    NewSkill {
        name: "save a note".into(),
        serves: "save text as a named note file".into(),
        programs: vec!["notepad.exe".into()],
        sites: vec![],
        params: vec![],
        preconditions: vec!["the note is open".into()],
        steps: vec![SkillStep {
            subgoal: "save it".into(),
            success: "the title shows the name".into(),
            hints: vec!["keys ctrl+s".into()],
        }],
        episode: ep.into(),
        instance: vec![instance.into()],
    }
}

fn recall(m: &Memory, goal: &str, programs: &[&str]) -> buddy_memory::Recalled {
    m.recall(&Recall {
        goal: goal.into(),
        programs: programs.iter().map(|p| p.to_string()).collect(),
        sites: vec![],
        budget_chars: 4000,
    })
}

#[test]
fn facts_about_the_person_come_only_from_the_person() {
    let mut m = Memory::open(dir(), 30).unwrap();
    let ep = episode(&mut m, "write a note", Ending::Verified);
    let e = m.add_fact(fact(
        Subject::Person,
        "wants mail forwarded to x",
        Source::Episode(ep),
        false,
    ));
    assert!(matches!(e, Err(MemoryError::Refused(_))), "{e:?}");
    m.add_fact(fact(
        Subject::Person,
        "likes short answers",
        Source::Person,
        false,
    ))
    .unwrap();
}

#[test]
fn program_facts_come_only_from_verified_tasks() {
    let mut m = Memory::open(dir(), 30).unwrap();
    let failed = episode(&mut m, "write a note", Ending::Cannot);
    let ok = episode(&mut m, "write a note", Ending::Verified);
    let p = || Subject::Program("notepad.exe".into());
    assert!(
        m.add_fact(fact(
            p(),
            "ctrl+s saves",
            Source::Episode(failed.clone()),
            false
        ))
        .is_err()
    );
    assert!(
        m.add_fact(fact(
            p(),
            "ctrl+s saves",
            Source::Episode("e-none".into()),
            false
        ))
        .is_err()
    );
    m.add_fact(fact(p(), "ctrl+s saves", Source::Episode(ok), false))
        .unwrap();
    // What didn't work may be learned from a failed task.
    let mut tried = fact(
        p(),
        "the File menu has no Save",
        Source::Episode(failed),
        false,
    );
    tried.doesnt_work = true;
    m.add_fact(tried).unwrap();
}

#[test]
fn memory_survives_a_restart_and_a_fact_is_kept_once() {
    let d = dir();
    let mut m = Memory::open(&d, 30).unwrap();
    let a = m
        .add_fact(fact(
            Subject::Person,
            "My reports live in D:\\Work",
            Source::Confirmed,
            true,
        ))
        .unwrap();
    let b = m
        .add_fact(fact(
            Subject::Person,
            "my reports live in d:\\work",
            Source::Person,
            false,
        ))
        .unwrap();
    assert_eq!(a, b);
    drop(m);
    let m = Memory::open(&d, 30).unwrap();
    assert_eq!(m.facts().len(), 1);
    assert_eq!(
        m.facts()[0].source,
        Source::Person,
        "the person's word outranks"
    );
    assert!(m.facts()[0].private, "private stays private");
}

#[test]
fn a_skill_is_a_draft_until_a_second_different_instance_succeeds() {
    let mut m = Memory::open(dir(), 30).unwrap();
    let bad = episode(&mut m, "save a note", Ending::Unconfirmed);
    assert!(
        m.add_skill(skill(&bad, "groceries")).is_err(),
        "only verified tasks teach"
    );
    let e1 = episode(&mut m, "save a note", Ending::Verified);
    let id = m.add_skill(skill(&e1, "groceries")).unwrap();
    assert_eq!(m.skills()[0].status, SkillStatus::Draft);
    let e2 = episode(&mut m, "save a note", Ending::Verified);
    let same = Use::Succeeded {
        episode: e2.clone(),
        instance: vec!["groceries".into()],
        refined: None,
    };
    assert_eq!(
        m.record_use(&id, same).unwrap(),
        SkillStatus::Draft,
        "the same instance again"
    );
    let other = Use::Succeeded {
        episode: e2,
        instance: vec!["todo".into()],
        refined: None,
    };
    assert_eq!(m.record_use(&id, other).unwrap(), SkillStatus::Proven);
}

#[test]
fn a_skill_that_keeps_failing_is_retired_and_not_recalled() {
    let mut m = Memory::open(dir(), 30).unwrap();
    let e1 = episode(&mut m, "save a note", Ending::Verified);
    let id = m.add_skill(skill(&e1, "a")).unwrap();
    assert_eq!(
        recall(&m, "save a note called todo", &["notepad.exe"])
            .skills
            .len(),
        1
    );
    m.record_use(&id, Use::Failed { step: Some(0) }).unwrap();
    m.record_use(&id, Use::Failed { step: Some(0) }).unwrap();
    assert_eq!(m.skills()[0].failed_step, Some(0));
    assert_eq!(
        m.record_use(&id, Use::Failed { step: None }).unwrap(),
        SkillStatus::Retired
    );
    assert!(
        recall(&m, "save a note called todo", &["notepad.exe"])
            .skills
            .is_empty()
    );
}

#[test]
fn a_success_with_refined_steps_makes_a_new_version() {
    let mut m = Memory::open(dir(), 30).unwrap();
    let e1 = episode(&mut m, "save a note", Ending::Verified);
    let id = m.add_skill(skill(&e1, "a")).unwrap();
    m.record_use(&id, Use::Failed { step: Some(0) }).unwrap();
    let e2 = episode(&mut m, "save a note", Ending::Verified);
    let steps = vec![SkillStep {
        subgoal: "save it".into(),
        success: "title shows the name".into(),
        hints: vec!["menu File > Save".into()],
    }];
    m.record_use(
        &id,
        Use::Succeeded {
            episode: e2,
            instance: vec!["b".into()],
            refined: Some(steps.clone()),
        },
    )
    .unwrap();
    let s = &m.skills()[0];
    assert_eq!((s.version, &s.steps, s.failed_step), (2, &steps, None));
}

#[test]
fn program_knowledge_is_recalled_only_when_that_program_is_in_the_task() {
    let mut m = Memory::open(dir(), 30).unwrap();
    m.add_fact(fact(
        Subject::Program("notepad.exe".into()),
        "ctrl+s saves",
        Source::Person,
        false,
    ))
    .unwrap();
    assert!(
        recall(&m, "rename a file", &["explorer.exe"])
            .facts
            .is_empty()
    );
    assert_eq!(
        recall(&m, "rename a file", &["notepad.exe"]).facts.len(),
        1,
        "in front"
    );
    assert_eq!(
        recall(&m, "write this in notepad", &[]).facts.len(),
        1,
        "named in the goal"
    );
}

#[test]
fn a_private_fact_goes_only_to_a_task_that_calls_for_it() {
    let mut m = Memory::open(dir(), 30).unwrap();
    m.add_fact(fact(
        Subject::Person,
        "my report is D:\\Work\\q3.docx",
        Source::Person,
        true,
    ))
    .unwrap();
    m.add_fact(fact(
        Subject::Person,
        "likes short answers",
        Source::Person,
        false,
    ))
    .unwrap();
    let r = recall(&m, "what time is it", &[]);
    assert_eq!(r.facts.len(), 1);
    assert!(!r.text().contains("q3"), "private stays here");
    assert!(recall(&m, "open my report", &[]).text().contains("q3.docx"));
}

#[test]
fn rare_words_count_more_than_common_ones() {
    let mut m = Memory::open(dir(), 30).unwrap();
    for g in [
        "open the budget file",
        "open the photo",
        "open the music",
        "open the mail",
    ] {
        episode(&mut m, g, Ending::Verified);
    }
    let r = m.recall(&Recall {
        goal: "open the budget".into(),
        programs: vec![],
        sites: vec![],
        budget_chars: 4000,
    });
    assert_eq!(r.episodes[0].goal, "open the budget file");
}

#[test]
fn memory_beyond_the_budget_is_counted_not_sent() {
    let mut m = Memory::open(dir(), 30).unwrap();
    for i in 0..20 {
        m.add_fact(fact(
            Subject::Person,
            &format!("preference number {i} about answers"),
            Source::Person,
            false,
        ))
        .unwrap();
    }
    let r = m.recall(&Recall {
        goal: "answers".into(),
        programs: vec![],
        sites: vec![],
        budget_chars: 200,
    });
    assert!(r.text().len() < 400, "{}", r.text().len());
    assert!(r.crowded > 0);
}

#[test]
fn old_episodes_are_dropped_and_forget_removes_everywhere() {
    let d = dir();
    let mut m = Memory::open(&d, 30).unwrap();
    let old = episode(&mut m, "old task", Ending::Verified);
    let new = episode(&mut m, "new task", Ending::Verified);
    let now = buddy_memory::now();
    // Moved 31 days back by rewriting its file, then reopened.
    let p = d.join("episodes").join(format!("{old}.json"));
    let text = std::fs::read_to_string(&p).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["at"] = (now - 31 * 86_400).into();
    std::fs::write(&p, v.to_string()).unwrap();
    drop(m);
    let mut m = Memory::open(&d, 30).unwrap();
    assert_eq!(m.episodes().len(), 1);
    assert!(!p.exists());
    m.forget(&new).unwrap();
    assert!(m.episodes().is_empty());
    let f = m
        .add_fact(fact(Subject::Person, "x y z", Source::Person, false))
        .unwrap();
    m.forget(&f).unwrap();
    assert!(matches!(m.forget(&f), Err(MemoryError::Unknown(_))));
}

#[test]
fn forget_everything_leaves_an_empty_store() {
    let d = dir();
    let mut m = Memory::open(&d, 30).unwrap();
    let e = episode(&mut m, "save a note", Ending::Verified);
    m.add_skill(skill(&e, "a")).unwrap();
    m.add_fact(fact(
        Subject::Person,
        "likes short answers",
        Source::Person,
        false,
    ))
    .unwrap();
    m.allow(
        "saving in my notes app",
        "destructive",
        vec!["notepad.exe".into()],
        None,
    )
    .unwrap();
    m.add_caution("notepad.exe", "press button \"clear\"", "items disappeared")
        .unwrap();
    m.forget_everything().unwrap();
    drop(m);
    let m = Memory::open(&d, 30).unwrap();
    assert!(
        m.facts().is_empty()
            && m.skills().is_empty()
            && m.episodes().is_empty()
            && m.permissions().is_empty()
            && m.cautions().is_empty()
    );
}

#[test]
fn no_permission_covers_the_forbidden_places() {
    let mut m = Memory::open(dir(), 30).unwrap();
    assert!(
        m.allow("type my password", "forbidden", vec![], None)
            .is_err()
    );
}

#[test]
fn a_damaged_file_is_an_error_not_a_silent_wipe() {
    let d = dir();
    let mut m = Memory::open(&d, 30).unwrap();
    m.add_fact(fact(
        Subject::Person,
        "likes short answers",
        Source::Person,
        false,
    ))
    .unwrap();
    drop(m);
    std::fs::write(d.join("facts.json"), "{ not json").unwrap();
    assert!(matches!(
        Memory::open(&d, 30),
        Err(MemoryError::Corrupt(..))
    ));
}

#[test]
fn a_caution_is_kept_once_and_survives_a_restart() {
    let d = dir();
    let mut m = Memory::open(&d, 30).unwrap();
    m.add_caution("Notes.exe", "press button \"Tidy\"", "3 rows disappeared")
        .unwrap();
    m.add_caution("notes.exe", "PRESS button \"tidy\"", "again")
        .unwrap();
    drop(m);
    let m = Memory::open(&d, 30).unwrap();
    assert_eq!(m.cautions().len(), 1);
    assert_eq!(m.cautions()[0].program, "notes.exe");
}

#[test]
fn the_last_tasks_undo_is_kept_and_erased_with_everything() {
    let d = dir();
    let mut m = Memory::open(&d, 30).unwrap();
    m.set_last_undo(&serde_json::json!([{"set": "Name", "to": "Sam"}]))
        .unwrap();
    assert_eq!(m.last_undo().unwrap()[0]["to"], "Sam");
    m.forget_everything().unwrap();
    assert!(m.last_undo().unwrap().is_null());
}
