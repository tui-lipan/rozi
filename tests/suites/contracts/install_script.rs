//! Contract tests for the bootstrap installers.
//!
//! Unix checks `install.sh` syntax and the PATH hint. Windows drives the functions out of the
//! real `install.ps1`, so a regression in what ships is what fails - a transcription of the
//! logic into Rust would keep passing while the installer rotted next to it.

use std::path::PathBuf;
use std::process::Command;

#[cfg(unix)]
fn install_sh() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh")
}

/// Everything in `install.sh` up to `main`: every function definition, plus the top-level setup
/// they read. Running this and stopping is what loads the real installer's functions without
/// letting it download anything.
///
/// Cut here in Rust rather than by piping the script through `sed` into `source <(…)`. That
/// depended on two things this test has no reason to depend on — a `sed` that reads
/// `/^main() {/,$d` the way GNU does, and a shell that sources a process substitution — and when
/// either came up empty the `source` still succeeded, so the only symptom was the *next* line
/// failing with `command not found`. A 127 that names a function is a mystery; it says nothing
/// about which half of the harness went missing. macOS failed exactly this way while `bash -n`
/// on the same script passed, which is the shape of a harness bug wearing an installer's name.
#[cfg(unix)]
fn installer_prelude() -> String {
    let script = std::fs::read_to_string(install_sh()).expect("read install.sh");
    let main = script
        .find("\nmain() {")
        .expect("install.sh defines `main`, which is what marks the end of its function block");
    script[..=main].to_string()
}

/// Load every function from `install.sh` without running `main`, then evaluate `body`.
#[cfg(unix)]
fn in_unix_installer_scope(body: &str) -> String {
    let prelude = installer_prelude();
    // Guards the cut itself, so a future `install.sh` that moves its functions below `main` fails
    // saying so instead of leaving every test to report its own function as merely missing.
    let defined = prelude
        .lines()
        .filter(|line| line.ends_with("() {"))
        .count();
    assert!(
        defined > 1,
        "the extracted prelude defines {defined} functions, so the cut is wrong, not the installer"
    );

    let script = temp_path("rozi-install-scope", "sh");
    std::fs::write(&script, format!("{prelude}\n{body}\n")).expect("write installer scope script");
    let output = Command::new("bash")
        .arg(&script)
        .output()
        .expect("run bash installer scope");
    let _ = std::fs::remove_file(&script);
    assert!(
        output.status.success(),
        "bash exited {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .replace("\r\n", "\n")
}

/// A scratch path in the system temp directory, unique per process and per call so the suite's
/// threads never collide. Deliberately not one of rozi's own directories: those belong to the
/// developer running the tests.
#[cfg(unix)]
fn temp_path(stem: &str, extension: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nonce = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("{stem}-{}-{nonce}.{extension}", std::process::id()))
}

#[cfg(unix)]
#[test]
fn unix_installer_has_valid_syntax() {
    let status = Command::new("bash")
        .arg("-n")
        .arg(install_sh())
        .status()
        .expect("run bash -n");
    assert!(status.success(), "install.sh failed bash -n");
}

#[cfg(unix)]
#[test]
fn unix_installer_rejects_macos_below_the_release_floor() {
    let printed = in_unix_installer_scope(
        r#"uname() {
  case "$1" in
    -s) printf '%s\n' "$TEST_OS" ;;
    -m) printf '%s\n' "$TEST_ARCH" ;;
  esac
}
sw_vers() { printf '%s\n' "$TEST_MACOS"; }
TEST_OS=Darwin
for TEST_ARCH in x86_64 arm64; do
  TEST_MACOS=12.7.6
  if rejection="$(target_triple 2>&1)"; then
    printf '%s\n' 'accepted unsupported macOS' >&2
    exit 1
  fi
  [[ "$rejection" == *'prebuilt rozi releases require macOS 13 or newer; build from source on older macOS'* ]]
  TEST_MACOS=13.0
  target_triple
done
TEST_OS=Linux
TEST_ARCH=x86_64
sw_vers() { exit 99; }
target_triple"#,
    );
    assert_eq!(
        printed,
        "x86_64-apple-darwin\naarch64-apple-darwin\nx86_64-unknown-linux-gnu"
    );
}

#[cfg(unix)]
#[test]
fn command_hint_on_path_is_a_single_run_line() {
    let printed = in_unix_installer_scope(
        r#"PATH="$HOME/.local/bin:$PATH"
command_hint"#,
    );
    assert_eq!(
        printed, "  Run  rozi",
        "on-PATH hint was not the compact Run line:\n{printed}"
    );
}

#[cfg(unix)]
#[test]
fn command_hint_off_path_prints_run_and_add() {
    let printed = in_unix_installer_scope(
        r#"PATH="/usr/bin:/bin"
command_hint"#,
    );
    let home = std::env::var("HOME").expect("HOME");
    let expected = format!(
        "\n! Not on PATH\n  Run     {home}/.local/bin/rozi\n  Add     export PATH=\"$HOME/.local/bin:$PATH\""
    );
    assert_eq!(
        printed, expected,
        "off-PATH hint was not the compact Run/Add block:\n{printed}"
    );
}

#[cfg(windows)]
fn install_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.ps1")
}

/// Dot-source every function in `install.ps1` and run `body` with them in scope.
///
/// Loading only the function definitions is what keeps the script's top-level body - which
/// downloads and installs - from running during a test. Loading *all* of them, rather than a list
/// each test names, is deliberate: a named list silently turns "this function gained a callee"
/// into an opaque PowerShell failure inside the harness, which is exactly how this helper first
/// broke.
#[cfg(windows)]
fn in_installer_scope(body: &str) -> String {
    let script = format!(
        "$ErrorActionPreference = 'Stop'
$ast = [System.Management.Automation.Language.Parser]::ParseFile('{path}', [ref]$null, [ref]$null)
$ast.FindAll({{ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
}}, $true) | ForEach-Object {{ . ([scriptblock]::Create($_.Extent.Text)) }}
{body}",
        path = install_script().display(),
    );

    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("run powershell");
    assert!(
        output.status.success(),
        "powershell exited {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .replace("\r\n", "\n")
}

/// A shell that already had the entry added to it is not the same as a shell that never will.
///
/// The persisted user PATH reaches new terminals; the process PATH is what resolves a command in
/// this one. They diverge for every shell that was open when the entry was added, and reporting
/// that shell as simply "not on PATH" would send someone to fix an environment that is already
/// correct.
#[cfg(windows)]
#[test]
fn path_state_separates_a_stale_session_from_a_missing_entry() {
    let bin = r"C:\U\AppData\Local\rozi\bin";
    let body = format!(
        "$bin = '{bin}'
Write-Output (Get-CommandHintState $bin \"C:\\a;$bin\" \"C:\\a;$bin\")
Write-Output (Get-CommandHintState $bin \"C:\\a;$bin\" 'C:\\a')
Write-Output (Get-CommandHintState $bin 'C:\\a' \"C:\\a;$bin\")
Write-Output (Get-CommandHintState $bin 'C:\\a' 'C:\\a')
Write-Output (Get-CommandHintState $bin '' '')"
    );
    let states = in_installer_scope(&body);

    assert_eq!(
        states.lines().collect::<Vec<_>>(),
        vec!["ready", "ready", "stale-session", "absent", "absent"],
        "PATH states did not classify as expected:\n{states}"
    );
}

/// PATH entries are compared the way Windows resolves them, and only that way.
///
/// A directory that merely starts with the same text is a different directory: matching it would
/// suppress the hint for someone who has `…\rozi\bin2` and no working command.
#[cfg(windows)]
#[test]
fn path_entry_matching_ignores_case_and_trailing_separators_but_not_prefixes() {
    let bin = r"C:\U\AppData\Local\rozi\bin";
    let body = format!(
        "$bin = '{bin}'
Write-Output (Test-PathContainsDirectory \"C:\\a;$bin;C:\\b\" $bin)
Write-Output (Test-PathContainsDirectory \"$bin\\\" $bin)
Write-Output (Test-PathContainsDirectory $bin.ToUpper() $bin)
Write-Output (Test-PathContainsDirectory \" $bin \" $bin)
Write-Output (Test-PathContainsDirectory \"${{bin}}2\" $bin)
Write-Output (Test-PathContainsDirectory 'C:\\a;C:\\b' $bin)"
    );
    let matches = in_installer_scope(&body);

    assert_eq!(
        matches.lines().collect::<Vec<_>>(),
        vec!["True", "True", "True", "True", "False", "False"],
        "PATH entry matching did not behave as expected:\n{matches}"
    );
}

/// Every PATH change the hint prints has to be safe to paste twice.
///
/// An installer hint is read as a recipe, and a recipe that appends unconditionally leaves a
/// duplicate entry behind on the second run.
#[cfg(windows)]
#[test]
fn the_printed_path_remediation_is_guarded_against_running_twice() {
    let body = r#"foreach ($state in 'absent','stale-session') {
    $parsed = [System.Management.Automation.Language.Parser]::ParseInput(
        ((Get-PathRemediation $state) -join "`n"), [ref]$null, [ref]$null)
    $writes = @($parsed.FindAll({ param($n)
        ($n -is [System.Management.Automation.Language.AssignmentStatementAst] -and
         $n.Left.Extent.Text -like '*env:Path*') -or
        ($n -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and
         $n.Member.Extent.Text -eq 'SetEnvironmentVariable') }, $true))
    foreach ($write in $writes) {
        $guarded = $false
        $parent = $write.Parent
        while ($null -ne $parent) {
            if ($parent -is [System.Management.Automation.Language.IfStatementAst] -and
                $parent.Clauses[0].Item1.Extent.Text -match '-notcontains') { $guarded = $true; break }
            $parent = $parent.Parent
        }
        Write-Output "$state|$guarded"
    }
}"#;
    let reported = in_installer_scope(body);

    let writes: Vec<&str> = reported.lines().filter(|line| !line.is_empty()).collect();
    assert!(
        writes.len() >= 3,
        "expected a persisted and a session write for 'absent' and a session write for \
         'stale-session', got:\n{reported}"
    );
    for line in &writes {
        let (state, guarded) = line.split_once('|').expect("state-tagged line");
        assert_eq!(
            guarded, "True",
            "a PATH write in the {state} block is not inside a `-notcontains` check, so pasting \
             that block twice duplicates the entry"
        );
    }
}

/// Each block has to stand on its own, because people paste one of them and not the other.
///
/// The two were once printed as a pair that shared a `$bin` defined only by the first, so anyone
/// who needed just the session fix - a terminal one entry behind, the common case - pasted a
/// snippet that died on an undefined variable. Comparing the variables a block *reads* against the
/// ones it *assigns* is what catches that; running the block cannot, because the persisted half
/// writes to the user's real environment.
#[cfg(windows)]
#[test]
fn path_remediation_defines_every_variable_it_uses() {
    let body = r#"foreach ($state in 'absent','stale-session') {
    $parsed = [System.Management.Automation.Language.Parser]::ParseInput(
        ((Get-PathRemediation $state) -join "`n"), [ref]$null, [ref]$null)
    $assigned = @($parsed.FindAll({ param($n)
        $n -is [System.Management.Automation.Language.AssignmentStatementAst] }, $true) |
        ForEach-Object { $_.Left } |
        Where-Object { $_ -is [System.Management.Automation.Language.VariableExpressionAst] } |
        ForEach-Object { $_.VariablePath.UserPath })
    $used = @($parsed.FindAll({ param($n)
        $n -is [System.Management.Automation.Language.VariableExpressionAst] }, $true) |
        Where-Object { -not $_.VariablePath.IsDriveQualified } |
        ForEach-Object { $_.VariablePath.UserPath } |
        Where-Object { $_ -notin @('true','false','null','_') } | Select-Object -Unique)
    Write-Output "$state|$(@($used | Where-Object { $_ -notin $assigned }) -join ',')"
}"#;
    let reported = in_installer_scope(body);

    for line in reported.lines().filter(|line| !line.is_empty()) {
        let (state, undefined) = line.split_once('|').expect("state-tagged line");
        assert!(
            undefined.is_empty(),
            "the {state} block reads variables it never defines ({undefined}), \
             so pasting it on its own fails"
        );
    }
}

/// The hint must not send anyone back through the installer to change PATH.
///
/// Re-running re-downloads the archive and re-verifies its checksum and signature to append one
/// string to the registry - and it does that work after the payload probe, so on a machine whose
/// application-control policy refuses the payload the re-run fails before ever reaching the PATH
/// code. `-AddToPath` stays correct at install time; it is not remediation.
#[cfg(windows)]
#[test]
fn the_hint_does_not_prescribe_reinstalling_to_fix_path() {
    let body = "$script:CDim = ''
$script:CReset = ''
Write-CommandHint 'C:\\U\\AppData\\Local\\rozi\\bin'";
    let printed = in_installer_scope(body);

    assert!(
        !printed.contains("-AddToPath"),
        "the PATH hint told the user to re-run the installer:\n{printed}"
    );
    assert!(
        !printed.contains("scriptblock]::Create"),
        "the PATH hint told the user to re-fetch and re-run the installer:\n{printed}"
    );
    assert!(
        printed.contains("Not on PATH"),
        "the PATH hint did not use the compact Not on PATH header:\n{printed}"
    );
    assert!(
        printed.contains("  Run     ") && printed.contains("  Add     "),
        "the PATH hint did not use the compact Run/Add labels:\n{printed}"
    );
    assert!(
        !printed.contains("Start it with"),
        "the PATH hint still used the padded Start it with copy:\n{printed}"
    );
}

/// `irm https://rozi.tui-lipan.dev/install.ps1 | iex` is the advertised Windows install, and `iex`
/// treats a leading U+FEFF as part of the first token, so a byte-order mark breaks every install.
/// Editors add one silently; this runs on every platform because the Windows-only tests that
/// parse the script would not run on the machine where the mark was introduced.
#[test]
fn install_ps1_has_no_byte_order_mark() {
    let script =
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("install.ps1"))
            .expect("read install.ps1");
    assert!(
        !script.starts_with(&[0xEF, 0xBB, 0xBF]),
        "install.ps1 starts with a UTF-8 byte-order mark, which breaks `irm … | iex`"
    );
}
