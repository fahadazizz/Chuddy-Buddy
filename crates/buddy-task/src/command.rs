//! The command line (PLAN.md §7.2): PowerShell, run as the person, the way a
//! skilled person uses a terminal. Before a command runs, PowerShell's own
//! parser says what it is made of (commands, the programs they resolve to,
//! file redirections, .NET member calls, code built at run time). For
//! commands that support it, PowerShell's own `-WhatIf` says exactly what
//! would change. Nothing here keeps a list of commands.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::Engine as _;
use serde::Deserialize;

/// What PowerShell's parser and command lookup say about a command line.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CommandFacts {
    /// Parse errors: a command that doesn't parse never runs.
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub commands: Vec<CommandInfo>,
    /// Output redirected to a file (`>`, `>>`): it writes.
    #[serde(default)]
    pub redirects: bool,
    /// .NET member calls (`[IO.File]::Delete(..)`, `$f.Delete()`).
    #[serde(default)]
    pub members: bool,
    /// A command whose name is only known at run time (`& $x`, `& { }`).
    #[serde(default)]
    pub dynamic: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CommandInfo {
    /// As written.
    pub name: String,
    /// "cmdlet", "function", "application", "externalscript", ... or
    /// "unknown" when PowerShell finds no such command.
    pub kind: String,
    /// What it resolves to (an alias to its command, a program to its file).
    pub resolved: String,
    /// The cmdlet's verb (Get, Remove, Send, ...), empty for programs.
    pub verb: String,
    /// PowerShell's own group for that verb (Get-Verb): Common, Data,
    /// Lifecycle, Diagnostic, Communications, Security, Other.
    #[serde(default)]
    pub group: String,
    /// It supports -WhatIf.
    pub whatif: bool,
}

/// What running a command gave.
#[derive(Debug, Clone, PartialEq)]
pub struct Ran {
    pub exit: i32,
    /// Standard output and errors, as text.
    pub output: String,
    pub timed_out: bool,
}

/// The parse and lookup, done by PowerShell itself. The command comes in an
/// environment variable, so no quoting can change it; nothing in it runs.
const FACTS: &str = r#"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$cmd = $env:BUDDY_CMD
$errs = $null; $tokens = $null
$ast = [System.Management.Automation.Language.Parser]::ParseInput($cmd, [ref]$tokens, [ref]$errs)
$out = [ordered]@{ errors = @($errs | ForEach-Object { $_.Message }); commands = @(); redirects = $false; members = $false; dynamic = $false }
foreach ($c in $ast.FindAll({ $args[0] -is [System.Management.Automation.Language.CommandAst] }, $true)) {
  $name = $c.GetCommandName()
  if (-not $name) { $out.dynamic = $true; continue }
  $info = [ordered]@{ name = $name; kind = 'unknown'; resolved = $name; verb = ''; group = ''; whatif = $false }
  $gc = Get-Command $name -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($gc -and $gc.CommandType -eq 'Alias') { $gc = Get-Command $gc.Definition -ErrorAction SilentlyContinue | Select-Object -First 1 }
  if ($gc) {
    $info.kind = "$($gc.CommandType)".ToLower(); $info.resolved = $gc.Name
    if ($gc.Verb) { $info.verb = $gc.Verb; $v = Get-Verb $gc.Verb; if ($v) { $info.group = "$($v.Group)" } }
    if ($gc.Parameters -and $gc.Parameters.ContainsKey('WhatIf')) { $info.whatif = $true }
  }
  $out.commands += $info
}
if ($ast.FindAll({ $args[0] -is [System.Management.Automation.Language.FileRedirectionAst] }, $true).Count) { $out.redirects = $true }
if ($ast.FindAll({ $args[0] -is [System.Management.Automation.Language.InvokeMemberExpressionAst] }, $true).Count) { $out.members = $true }
$out | ConvertTo-Json -Depth 4 -Compress
"#;

/// Most output kept from a command.
const OUTPUT_CHARS: usize = 6000;

fn encoded(script: &str) -> String {
    let wide: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(wide)
}

/// Runs a PowerShell script in the person's home folder, with a time limit:
/// past it, the process and everything it started are ended.
fn powershell(script: &str, cmd: Option<&str>, limit: Duration) -> Result<Ran, String> {
    let mut c = Command::new("powershell.exe");
    c.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-EncodedCommand",
        &encoded(script),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    if let Some(home) = std::env::var_os("USERPROFILE") {
        c.current_dir(home);
    }
    if let Some(cmd) = cmd {
        c.env("BUDDY_CMD", cmd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = c
        .spawn()
        .map_err(|e| format!("PowerShell didn't start: {e}"))?;
    let pid = child.id();
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut o = Vec::new();
        let _ = out.read_to_end(&mut o);
        o
    });
    let err_reader = std::thread::spawn(move || {
        let mut e = Vec::new();
        let _ = err.read_to_end(&mut e);
        e
    });
    let started = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if started.elapsed() >= limit => {
                timed_out = true;
                // The whole tree: a command may have started others.
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => return Err(format!("waiting for PowerShell: {e}")),
        }
    };
    let mut text = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    let errors = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
    if !errors.trim().is_empty() {
        text.push_str(&errors);
    }
    if text.chars().count() > OUTPUT_CHARS {
        text = format!(
            "{}\n… (output cut at {OUTPUT_CHARS} characters)",
            text.chars().take(OUTPUT_CHARS).collect::<String>()
        );
    }
    Ok(Ran {
        exit: status.and_then(|s| s.code()).unwrap_or(-1),
        output: text,
        timed_out,
    })
}

/// What the command is made of, from PowerShell's parser (runs nothing).
pub fn facts(cmd: &str) -> Result<CommandFacts, String> {
    let r = powershell(FACTS, Some(cmd), Duration::from_secs(20))?;
    let json = r
        .output
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'));
    let json = json.ok_or_else(|| format!("PowerShell gave no analysis: {}", r.output.trim()))?;
    serde_json::from_str(json).map_err(|e| format!("PowerShell's analysis didn't read: {e}"))
}

/// What the command would change, from PowerShell's own -WhatIf, for
/// commands that all support it (the caller checks): nothing changes.
pub fn preview(cmd: &str) -> Result<Vec<String>, String> {
    let script = format!(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8\n$WhatIfPreference = $true\n{cmd}"
    );
    let r = powershell(&script, None, Duration::from_secs(30))?;
    Ok(r.output
        .lines()
        .filter_map(|l| {
            l.trim()
                .strip_prefix("What if:")
                .map(|w| w.trim().to_owned())
        })
        .collect())
}

/// Runs the command, as the person, in their home folder.
pub fn run(cmd: &str, limit: Duration) -> Result<Ran, String> {
    let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8\n{cmd}");
    powershell(&script, None, limit)
}

/// The targets a preview names: `... on target "C:\x.txt"` (some say
/// `"Path: C:\x.txt"`).
pub fn targets(preview: &[String]) -> Vec<String> {
    preview
        .iter()
        .filter_map(|l| {
            let (_, rest) = l.split_once("on target \"")?;
            let t = rest.rsplit_once('"').map(|(t, _)| t).unwrap_or(rest);
            let t = t.strip_prefix("Path: ").unwrap_or(t);
            Some(t.trim().to_owned())
        })
        .filter(|t| !t.is_empty())
        .collect()
}

/// Copies files that are about to change into `dir`, so they can be put
/// back (§6.3). Folders and missing paths are skipped. Returns (original,
/// copy) pairs.
pub fn set_aside(paths: &[String], dir: &std::path::Path) -> Vec<(String, String)> {
    let mut kept = Vec::new();
    if std::fs::create_dir_all(dir).is_err() {
        return kept;
    }
    for (i, p) in paths.iter().enumerate() {
        let src = std::path::Path::new(p);
        if !src.is_file() {
            continue;
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let copy = dir.join(format!("{i}-{name}"));
        if std::fs::copy(src, &copy).is_ok() {
            kept.push((p.clone(), copy.to_string_lossy().into_owned()));
        }
    }
    kept
}

/// Puts a set-aside copy back where it was.
pub fn restore(copy: &str, original: &str) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(original).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::copy(copy, original)
        .map(|_| ())
        .map_err(|e| format!("couldn't put back {original}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_reads_a_command_without_running_it() {
        let f = facts("rm .\\a.txt; Get-ChildItem | Select-Object -First 1; git status > out.txt")
            .unwrap();
        assert!(f.errors.is_empty(), "{f:?}");
        let rm = &f.commands[0];
        assert_eq!(
            (rm.resolved.as_str(), rm.verb.as_str(), rm.whatif),
            ("Remove-Item", "Remove", true)
        );
        assert_eq!(f.commands[1].verb, "Get");
        assert_eq!(f.commands[1].group, "Common");
        assert!(f.redirects);
        assert!(f.commands.iter().any(|c| c.name == "git"));
        let f = facts("[IO.File]::Delete('x'); & $sb").unwrap();
        assert!(f.members && f.dynamic);
        assert!(!facts("Get-ChildItem (").unwrap().errors.is_empty());
    }

    #[test]
    fn a_preview_names_what_would_change_and_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("buddy-cmd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("keep.txt");
        std::fs::write(&f, "hi").unwrap();
        let cmd = format!("Remove-Item -LiteralPath '{}'", f.display());
        let lines = preview(&cmd).unwrap();
        assert!(f.exists(), "a preview changes nothing");
        assert_eq!(targets(&lines), vec![f.display().to_string()], "{lines:?}");

        // Set aside, run for real, put back.
        let kept = set_aside(&targets(&lines), &dir.join("aside"));
        assert_eq!(kept.len(), 1);
        let r = run(&cmd, Duration::from_secs(30)).unwrap();
        assert_eq!(r.exit, 0, "{}", r.output);
        assert!(!f.exists());
        restore(&kept[0].1, &kept[0].0).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_past_its_time_is_ended() {
        let r = run("Start-Sleep -Seconds 30", Duration::from_millis(1500)).unwrap();
        assert!(r.timed_out);
    }
}
