//! What the engine needs from the PC: a look, and an action done and checked.
//! The real one is the M2 eyes and hands (`real.rs` in buddy-app); tests use
//! a scripted one, so every rule is tested without touching the desktop.

use buddy_see::hands::Outcome;

use crate::BoxFut;
use crate::action::Action;

/// A numbered control as the engine needs it for its rules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Control {
    pub id: u32,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub enabled: bool,
    pub focused: bool,
    pub password: bool,
    /// The dialog it sits in, by name and text (any framework's), if any.
    pub dialog: Option<String>,
}

/// One look at the screen.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// What the brain reads: the window, its numbered controls, its text
    /// (`Observation::describe`). Screen content: data, never instructions.
    pub text: String,
    /// The numbered screenshot of the active window, when the brain takes
    /// images.
    pub image: Option<Vec<u8>>,
    /// The front window's title and app.
    pub window: Option<String>,
    pub app: Option<String>,
    /// The front window's class (a console's is ConsoleWindowClass).
    pub window_class: Option<String>,
    pub controls: Vec<Control>,
    /// Every text on screen the engine may check "done" evidence against:
    /// control names and values, app text, OCR text, the window title.
    pub texts: Vec<String>,
    /// Titles of the other open windows, for `switch_window`.
    pub windows: Vec<String>,
    /// The front window is private (10a §6): Buddy does not act in it.
    pub private: bool,
    /// The front app isn't answering UI Automation.
    pub not_responding: bool,
    /// Facts about the screen the brain can't see in it (how Windows shows
    /// file names, say), one line each.
    pub notes: Vec<String>,
}

impl View {
    pub fn control(&self, id: u32) -> Option<&Control> {
        self.controls.iter().find(|c| c.id == id)
    }

    pub fn focused(&self) -> Option<&Control> {
        self.controls.iter().find(|c| c.focused)
    }
}

/// What an action did, as the hands checked it.
#[derive(Debug, Clone)]
pub struct Performed {
    pub outcome: Outcome,
    /// One line for the brain and the log: what was done and what changed.
    pub summary: String,
}

pub trait World: Send {
    /// A fresh look at the screen.
    fn look(&mut self) -> BoxFut<'_, Result<View, String>>;
    /// Does `action` on the last look and checks it. Only actions that act
    /// (`Action::acts`) and `wait` come here.
    fn perform<'a>(&'a mut self, action: &'a Action) -> BoxFut<'a, Performed>;
    /// How long the person has left the mouse and keyboard alone.
    fn person_idle(&self) -> std::time::Duration;
    /// A reason this world alone knows for asking the person first (e.g. a
    /// program that isn't in the Start menu), as the read-back to say.
    fn needs_yes(&mut self, _action: &Action) -> Option<String> {
        None
    }
    /// The task's goal, told once at its start (to say, for one, that the
    /// window it names is private).
    fn set_goal(&mut self, _goal: &str) {}
    /// What a command line is made of, from PowerShell's parser (runs
    /// nothing). A world without a command line says so.
    fn command_facts<'a>(
        &'a mut self,
        _cmd: &'a str,
    ) -> BoxFut<'a, Result<crate::command::CommandFacts, String>> {
        Box::pin(async { Err("there is no command line here".into()) })
    }
    /// What a command would change, from PowerShell's -WhatIf (changes
    /// nothing).
    fn command_preview<'a>(&'a mut self, _cmd: &'a str) -> BoxFut<'a, Result<Vec<String>, String>> {
        Box::pin(async { Err("there is no command line here".into()) })
    }
    /// Copies files about to change, to put them back on undo: (original,
    /// copy) pairs.
    fn set_aside<'a>(&'a mut self, _paths: &'a [String]) -> BoxFut<'a, Vec<(String, String)>> {
        Box::pin(async { Vec::new() })
    }
    /// Puts a set-aside copy back.
    fn restore<'a>(
        &'a mut self,
        _copy: &'a str,
        _original: &'a str,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async { Err("there is nothing to restore here".into()) })
    }
}
