//! Windows Task Scheduler. A console executable started directly on the
//! interactive desktop would flash a window on every poll. Use the built-in
//! GUI script host to run it hidden with a private copy of the install PATH.
//! Only install/status/uninstall use the Task Scheduler COM bridge.

use anyhow::Result;
use std::path::Path;

/// Windows Script Host reads ANSI by default. JSON quotes the data, and
/// UTF-16 escapes preserve Unicode (including JS line separators).
fn literal(value: &str) -> Result<String> {
    use std::fmt::Write;
    let mut s = String::new();
    for c in serde_json::to_string(value)?.encode_utf16() {
        if c < 128 {
            s.push(c as u8 as char);
        } else {
            write!(s, "\\u{c:04x}")?;
        }
    }
    Ok(s)
}

pub(super) fn launcher(bin: &Path, env: &[(String, String)]) -> Result<String> {
    use std::fmt::Write;
    let bin = literal(&bin.to_string_lossy())?;
    let path = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let mut script = format!("// eom-bin {bin}\n// eom-path {}\n", literal(path)?);
    script.push_str(
        r#"var shell = new ActiveXObject("WScript.Shell");
var env = shell.Environment("Process");
"#,
    );
    for (k, v) in env {
        writeln!(script, "env.Item({}) = {};", literal(k)?, literal(v)?)?;
    }
    // Run expands percent variables. Expand the path once, as a single
    // quoted command word. No cmd.exe, and no project text on the command line.
    writeln!(script, "env.Item(\"EOM_TIMER_EXE\") = {bin};")?;
    script.push_str(
        r#"WScript.Quit(shell.Run('"%EOM_TIMER_EXE%" poll --all --once --notify', 0, true));
"#,
    );
    Ok(script)
}

#[cfg(windows)]
pub(super) fn manage(operation: &str, name: &str, file: &Path) -> Result<bool> {
    use anyhow::Context;
    let action = crate::paths::canonical_lenient(file);
    let reply = crate::win::powershell(MANAGE, &[
        ("EOM_TASK_NAME", name),
        ("EOM_TASK_ACTION", &action.to_string_lossy()),
        ("EOM_TASK_OPERATION", operation),
    ]).context("Cannot manage the current user's task. Check that Task Scheduler, Windows PowerShell and Windows Script Host are allowed by policy.")?;
    Ok(reply.trim() == "active")
}

// 1 = TASK_TRIGGER_TIME, 0 = TASK_ACTION_EXEC, 2 = IgnoreNew,
// 2 = TASK_CREATE, 4 = TASK_UPDATE, 3 = TASK_LOGON_INTERACTIVE_TOKEN,
// 0 = TASK_RUNLEVEL_LUA. Omit Duration to repeat indefinitely.
const MANAGE: &str = r#"
function Assert-EomTask($current, $description, $path, $argsForTask) {
    if (!$current) { return }
    $definition = $current.Definition
    if ($definition.RegistrationInfo.Description -ne $description -or
        $definition.Actions.Count -ne 1 -or
        $definition.Actions.Item(1).Type -ne 0 -or
        $definition.Actions.Item(1).Path -ne $path -or
        $definition.Actions.Item(1).Arguments -ne $argsForTask) {
        throw "The task '$($current.Name)' does not match EO Mini. Check its action and resolve the name conflict in Task Scheduler before retrying."
    }
}
$service = New-Object -ComObject Schedule.Service
$service.Connect()
$folder = $service.GetFolder('\')
$name = $env:EOM_TASK_NAME
$path = Join-Path $env:SystemRoot 'System32\wscript.exe'
$argsForTask = '//B //NoLogo //E:JScript "' + $env:EOM_TASK_ACTION + '"'
$description = 'EO Mini checks all enabled projects every 10 minutes.'
$current = $folder.GetTasks(1) | Where-Object { $_.Name -eq $name }
Assert-EomTask $current $description $path $argsForTask
if ($env:EOM_TASK_OPERATION -eq 'install') {
    if (!(Test-Path -LiteralPath $path)) { throw 'Windows Script Host is missing.' }
    foreach ($scope in 'HKCU:', 'HKLM:') {
        $policy = Join-Path $scope 'Software\Microsoft\Windows Script Host\Settings'
        if ((Get-ItemProperty -LiteralPath $policy -Name Enabled -ErrorAction SilentlyContinue).Enabled -eq 0) {
            throw 'Windows Script Host is disabled by policy.'
        }
    }
    $task = $service.NewTask(0)
    $task.RegistrationInfo.Description = $description
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $task.Principal.UserId = $user
    $task.Principal.LogonType = 3
    $task.Principal.RunLevel = 0
    $task.Settings.DisallowStartIfOnBatteries = $false
    $task.Settings.StopIfGoingOnBatteries = $false
    $task.Settings.WakeToRun = $false
    $task.Settings.MultipleInstances = 2
    $task.Settings.StartWhenAvailable = $true
    $trigger = $task.Triggers.Create(1)
    $trigger.StartBoundary = (Get-Date).AddMinutes(1).ToString('s')
    $trigger.Repetition.Interval = 'PT10M'
    $action = $task.Actions.Create(0)
    $action.Path = $path
    $action.Arguments = $argsForTask
    $action.WorkingDirectory = Split-Path -Parent $env:EOM_TASK_ACTION
    $flags = if ($current) { 4 } else { 2 }
    $null = $folder.RegisterTaskDefinition($name, $task, $flags, $user, $null, 3)
    'active'
} else {
    if (!$current) { return }
    if ($env:EOM_TASK_OPERATION -eq 'remove') {
        $folder.DeleteTask($name, 0)
    } elseif ($current.Enabled) {
        'active'
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn task_management_script_parses_without_registering_a_task() {
        crate::win::powershell(
            "$null = [ScriptBlock]::Create($env:EOM_TEST_BRIDGE)",
            &[("EOM_TEST_BRIDGE", MANAGE)],
        )
        .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn unrelated_task_is_rejected_before_install_or_removal() {
        let guard = MANAGE.split_once("$service = New-Object").unwrap().0;
        let out = crate::win::powershell(
            r#"
. ([ScriptBlock]::Create($env:EOM_TEST_GUARD))
$task = @{ Name='EO Mini Poll test'; Definition=@{ RegistrationInfo=@{ Description='unrelated' } } }
try { Assert-EomTask $task 'owned' 'path' 'arguments' }
catch { 'rejected' }
"#,
            &[("EOM_TEST_GUARD", guard)],
        )
        .unwrap();
        assert_eq!(out.trim(), "rejected");
    }

    #[test]
    fn hidden_launcher_quotes_unicode_and_preserves_paths() {
        let bin = Path::new(r"C:\a b & éxample\eom.exe");
        let env = vec![
            ("PATH".into(), "x;y".into()),
            ("EOM_NOTIFY_CMD".into(), "a\"\nwhoami".into()),
        ];
        let js = launcher(bin, &env).unwrap();
        assert!(js.is_ascii());
        assert!(js.contains(r#"a\"\nwhoami"#));
        assert!(js.contains("poll --all --once --notify', 0, true"));
        assert_eq!(crate::timer::recorded_bin(&js).as_deref(), Some(bin));
        assert_eq!(crate::timer::recorded_path(&js).unwrap(), "x;y");
        assert!(MANAGE.contains("LogonType = 3"));
        assert!(MANAGE.contains("RunLevel = 0"));
        assert!(MANAGE.contains("Repetition.Interval = 'PT10M'"));
        assert!(MANAGE.contains("MultipleInstances = 2"));
    }
}
