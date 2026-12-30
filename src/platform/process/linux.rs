//! Linux `ProcessInspector` implementation (cross-platform plan Phase 9).
//!
//! Both operations key off `/proc`: `cwd` reads `/proc/<pid>/cwd` for the PTY child's own pid;
//! `foreground_program` reads `/proc/<pgid>/comm` for the PTY's current foreground process-group
//! leader. `foreground_job` additionally scans `/proc/*/stat` for group members so wrapped agents
//! and package runners can be identified from bounded argument and environment reads.

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use super::PtyProcess;

use super::{ForegroundJob, ForegroundLaunch, ForegroundProcess, ProcessInspector};

const MAX_FOREGROUND_PROCESSES: usize = 64;
const MAX_PROC_BYTES: u64 = 64 * 1024;
const MAX_ARG_COUNT: usize = 128;
const MAX_ARG_CHARS: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmapsSummary {
    pub rss_kib: u64,
    pub pss_kib: u64,
    pub pss_anon_kib: u64,
    pub pss_file_kib: u64,
    pub pss_shmem_kib: u64,
    pub private_clean_kib: u64,
    pub private_dirty_kib: u64,
    pub anonymous_kib: u64,
    pub swap_kib: u64,
}

impl SmapsSummary {
    pub fn private_kib(self) -> u64 {
        self.private_clean_kib
            .saturating_add(self.private_dirty_kib)
    }
}

/// Parse aggregate fields from Linux `smaps_rollup` or full `smaps` content.
/// Unknown kernel-version-specific fields are intentionally ignored.
pub fn parse_smaps(input: &str) -> Result<SmapsSummary, String> {
    let mut summary = SmapsSummary::default();
    let mut saw_rss = false;
    for line in input.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let target = match name {
            "Rss" => {
                saw_rss = true;
                &mut summary.rss_kib
            }
            "Pss" => &mut summary.pss_kib,
            "Pss_Anon" => &mut summary.pss_anon_kib,
            "Pss_File" => &mut summary.pss_file_kib,
            "Pss_Shmem" => &mut summary.pss_shmem_kib,
            "Private_Clean" => &mut summary.private_clean_kib,
            "Private_Dirty" => &mut summary.private_dirty_kib,
            "Anonymous" => &mut summary.anonymous_kib,
            "Swap" => &mut summary.swap_kib,
            _ => continue,
        };
        let mut fields = rest.split_whitespace();
        let value = fields
            .next()
            .ok_or_else(|| format!("missing value for {name}"))?
            .parse::<u64>()
            .map_err(|_| format!("invalid value for {name}"))?;
        if fields.next() != Some("kB") || fields.next().is_some() {
            return Err(format!("invalid unit for {name}"));
        }
        *target = target
            .checked_add(value)
            .ok_or_else(|| format!("overflow while summing {name}"))?;
    }
    saw_rss
        .then_some(summary)
        .ok_or_else(|| "smaps input contains no Rss field".to_string())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LinuxProcessInspector;

impl ProcessInspector for LinuxProcessInspector {
    fn cwd(&self, pty: &dyn PtyProcess) -> Option<PathBuf> {
        let pid = pty.pid()?;
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    fn shell_job(&self, pty: &dyn PtyProcess) -> Option<u32> {
        let group = u32::try_from(pty.foreground_process_group_id()?).ok()?;
        (Some(group) != pty.pid()).then_some(group)
    }

    fn process_cwd(&self, pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    fn foreground_program(&self, pty: &dyn PtyProcess) -> Option<String> {
        let pgid = pty.foreground_process_group_id()?;
        let comm = std::fs::read_to_string(format!("/proc/{pgid}/comm")).ok()?;
        let name = comm.trim();
        (!name.is_empty()).then(|| name.to_string())
    }

    fn foreground_process(&self, pty: &dyn PtyProcess) -> Option<ForegroundProcess> {
        let process_group_id = pty.foreground_process_group_id()?.try_into().ok()?;
        process_group_member(process_group_id, process_group_id)
    }

    fn foreground_launch(&self, pty: &dyn PtyProcess) -> Option<ForegroundLaunch> {
        let pgid = pty.foreground_process_group_id()?;
        let executable = process_executable(pgid.try_into().ok()?);
        let argv = read_nul_records(&format!("/proc/{pgid}/cmdline"));
        (executable.is_some() || !argv.is_empty()).then_some(ForegroundLaunch { executable, argv })
    }

    fn foreground_job(&self, pty: &dyn PtyProcess) -> Option<ForegroundJob> {
        foreground_job_for_group(
            pty.foreground_process_group_id()?.try_into().ok()?,
            &scan_processes(),
        )
    }

    fn foreground_job_in(
        &self,
        pty: &dyn PtyProcess,
        scan: &super::ProcessScan,
    ) -> Option<ForegroundJob> {
        foreground_job_for_group(
            pty.foreground_process_group_id()?.try_into().ok()?,
            &scan.entries,
        )
    }
}

fn process_executable(pid: u32) -> Option<PathBuf> {
    let link = format!("/proc/{pid}/exe");
    let path = std::fs::read_link(&link)
        .ok()
        .filter(|path| path.is_absolute())?;
    let Some(original) = path.as_os_str().as_bytes().strip_suffix(b" (deleted)") else {
        return Some(path);
    };
    // Keep an actual executable name ending in " (deleted)". A kernel suffix names a
    // different inode or a missing file.
    if std::fs::metadata(&path)
        .ok()
        .zip(std::fs::metadata(&link).ok())
        .is_some_and(|(named, running)| {
            named.dev() == running.dev() && named.ino() == running.ino()
        })
    {
        return Some(path);
    }
    Some(PathBuf::from(OsStr::from_bytes(original)))
}

/// One process from the shared table walk: enough to decide group membership without the
/// expensive per-process reads.
#[derive(Clone, Debug)]
pub struct ScannedProcess {
    pid: u32,
    process_group_id: u32,
}

/// Walk `/proc` once, recording each process's group. This is the part every pane used to repeat;
/// see [`super::ProcessScan`].
pub fn scan_processes() -> Vec<ScannedProcess> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut scanned = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .filter(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        // A process that exits between the readdir and this read simply drops out, exactly as it
        // did when each pane walked separately.
        let Some((process_group_id, _)) = read_process_stat(pid) else {
            continue;
        };
        scanned.push(ScannedProcess {
            pid,
            process_group_id,
        });
    }
    scanned
}

fn foreground_job_for_group(
    process_group_id: u32,
    scanned: &[ScannedProcess],
) -> Option<ForegroundJob> {
    let mut processes = Vec::new();
    // The group leader stays first even if it is not in the scan (it may have exited between the
    // walk and now, or the walk may have been skipped entirely).
    if let Some(process) = process_group_member(process_group_id, process_group_id) {
        processes.push(process);
    }
    for entry in scanned {
        if entry.process_group_id != process_group_id || entry.pid == process_group_id {
            continue;
        }
        let Some(process) = process_group_member(process_group_id, entry.pid) else {
            continue;
        };
        processes.push(process);
        if processes.len() == MAX_FOREGROUND_PROCESSES {
            break;
        }
    }
    processes.sort_unstable_by_key(|process| (process.pid != process_group_id, process.pid));
    (!processes.is_empty()).then_some(ForegroundJob {
        process_group_id,
        processes,
    })
}

fn process_group_member(process_group_id: u32, pid: u32) -> Option<ForegroundProcess> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (group, name) = parse_process_stat(&stat)?;
    (group == process_group_id).then(|| process_details(pid, name, &stat))
}

fn process_details(pid: u32, name: String, stat: &str) -> ForegroundProcess {
    ForegroundProcess {
        pid,
        started: parse_start_time(stat),
        name,
        executable: process_executable(pid).map(|path| path.to_string_lossy().into_owned()),
        argv: read_nul_records(&format!("/proc/{pid}/cmdline")),
        agent_hint: read_agent_hint(&format!("/proc/{pid}/environ")),
    }
}

pub(super) fn process_with_parent(pid: u32) -> Option<(u32, ForegroundProcess)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, name) = parse_process_stat(&stat)?;
    Some((parent_from_stat(&stat)?, process_details(pid, name, &stat)))
}

fn parent_from_stat(stat: &str) -> Option<u32> {
    stat.get(stat.rfind(')')? + 2..)?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

pub(super) fn identity(pid: u32) -> Option<super::ProcessIdentity> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let name = stat.get(stat.find('(')? + 1..close)?.to_string();
    let parent = parent_from_stat(&stat)?;
    let argv0 = read_nul_records(&format!("/proc/{pid}/cmdline"))
        .into_iter()
        .next();
    Some(super::ProcessIdentity {
        parent,
        name,
        argv0,
    })
}

fn read_process_stat(pid: u32) -> Option<(u32, String)> {
    parse_process_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

fn parse_process_stat(stat: &str) -> Option<(u32, String)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat.get(open + 1..close)?.to_string();
    let fields: Vec<_> = stat.get(close + 2..)?.split_whitespace().collect();
    let process_group_id = fields.get(2)?.parse().ok()?;
    Some((process_group_id, name))
}

/// When the process started, in clock ticks since boot: field 22 of `/proc/<pid>/stat`.
pub(crate) fn start_time(pid: u32) -> Option<u64> {
    parse_start_time(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

fn parse_start_time(stat: &str) -> Option<u64> {
    // Fields after the parenthesised name start at field 3, so field 22 is the twentieth.
    let close = stat.rfind(')')?;
    stat.get(close + 2..)?
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

/// CPU time a process has consumed, tied to the start time that identifies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessCpuTime {
    /// Field 22 of `/proc/<pid>/stat`; a different value means the PID was reused.
    pub start_ticks: u64,
    /// User plus system time, fields 14 and 15, in [`clock_ticks_per_second`] units.
    pub cpu_ticks: u64,
}

/// The user plus system CPU time `pid` has consumed so far.
pub fn cpu_time(pid: u32) -> Option<ProcessCpuTime> {
    parse_cpu_time(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The unit of `/proc/<pid>/stat` time fields.
pub fn clock_ticks_per_second() -> u64 {
    // SAFETY: `sysconf` has no preconditions.
    u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).unwrap_or(100)
}

fn parse_cpu_time(stat: &str) -> Option<ProcessCpuTime> {
    let close = stat.rfind(')')?;
    let fields: Vec<_> = stat.get(close + 2..)?.split_whitespace().collect();
    let field = |number: usize| fields.get(number - 3)?.parse::<u64>().ok();
    Some(ProcessCpuTime {
        start_ticks: field(22)?,
        cpu_ticks: field(14)?.checked_add(field(15)?)?,
    })
}

fn read_bounded(path: &str) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_PROC_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn read_nul_records(path: &str) -> Vec<String> {
    read_bounded(path)
        .unwrap_or_default()
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .take(MAX_ARG_COUNT)
        .map(|part| {
            String::from_utf8_lossy(part)
                .chars()
                .take(MAX_ARG_CHARS)
                .collect()
        })
        .collect()
}

fn parse_agent_hint(bytes: &[u8]) -> Option<String> {
    let records = bytes.split(|byte| *byte == 0);
    for key in [b"ROZI_AGENT=".as_slice(), b"HERDR_AGENT=".as_slice()] {
        for record in records.clone() {
            if let Some(value) = record.strip_prefix(key)
                && !value.is_empty()
            {
                return Some(String::from_utf8_lossy(value).chars().take(64).collect());
            }
        }
    }
    None
}

fn read_agent_hint(path: &str) -> Option<String> {
    parse_agent_hint(&read_bounded(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    #[test]
    fn replaced_executable_keeps_its_original_name() {
        let dir = crate::test_support::socket_safe_temp_dir()
            .join(format!("rozi-executable-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let executable = dir.join("sh (deleted)");
        std::fs::copy("/bin/sh", &executable).unwrap();
        let mut command = Command::new(&executable);
        command
            .arg0("sh")
            .args(["-c", "printf .; read -r line"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // Another test's fork can still hold the copy open for writing.
        let mut child = crate::platform::command::spawn_retrying_on_busy(&mut command).unwrap();
        child.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
        let before = process_executable(child.id());
        std::fs::remove_file(&executable).unwrap();
        std::fs::copy("/bin/sh", &executable).unwrap();
        let after = process_executable(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(&executable).unwrap();
        std::fs::remove_dir(&dir).unwrap();

        assert_eq!(before.as_deref(), Some(executable.as_path()));
        assert_eq!(after.as_deref(), Some(executable.as_path()));
    }

    #[test]
    fn reports_cwd_and_foreground_program_for_a_live_child() {
        let pty = tui_lipan::TerminalPty::spawn(
            tui_lipan::TerminalPtyConfig::new("/bin/sh")
                .arg("-c")
                .arg("cd /tmp && exec sleep 30"),
            |_event| {},
        )
        .expect("spawn");

        // Poll until the child has chdir'd and exec'd into `sleep`, bounded for slow CI.
        let inspector = LinuxProcessInspector;
        let expected = (Some(PathBuf::from("/tmp")), Some("sleep".to_string()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut observed = (inspector.cwd(&pty), inspector.foreground_program(&pty));
        while observed != expected && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            observed = (inspector.cwd(&pty), inspector.foreground_program(&pty));
        }
        assert_eq!(observed, expected);

        drop(pty);
    }

    #[test]
    fn cpu_time_parser_sums_user_and_system_ticks() {
        let stat = "42 (a) b) S 1 42 42 0 -1 0 0 0 0 0 150 25 0 0 20 0 1 0 98765 0 0";
        assert_eq!(
            parse_cpu_time(stat),
            Some(ProcessCpuTime {
                start_ticks: 98765,
                cpu_ticks: 175,
            })
        );
        assert!(cpu_time(std::process::id()).is_some());
    }

    #[test]
    fn stat_parser_handles_spaces_and_parentheses_in_comm() {
        assert_eq!(
            parse_process_stat("42 (node worker (agent)) S 1 777 777 0 -1"),
            Some((777, "node worker (agent)".into()))
        );
    }

    #[test]
    fn start_time_is_field_twenty_two_even_with_spaces_in_comm() {
        let stat = "42 (a (b) c) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 153643 20 21";
        assert_eq!(parse_start_time(stat), Some(153_643));
        assert_eq!(parse_start_time("42 (short) S 1 2"), None);
        let own = start_time(std::process::id()).expect("own start time");
        assert!(!super::super::process_gone(std::process::id(), Some(own)));
        assert!(super::super::process_gone(
            std::process::id(),
            Some(own + 1)
        ));
        assert!(!super::super::process_gone(std::process::id(), None));
    }

    #[test]
    fn agent_hint_prefers_rozi_and_accepts_herdr() {
        assert_eq!(
            parse_agent_hint(b"HERDR_AGENT=claude\0ROZI_AGENT=codex\0"),
            Some("codex".into())
        );
        assert_eq!(
            parse_agent_hint(b"PATH=/bin\0HERDR_AGENT=opencode\0"),
            Some("opencode".into())
        );
    }

    #[test]
    fn smaps_parser_reads_rollup_fixture() {
        let summary = parse_smaps(include_str!(
            "../../../tests/fixtures/proc/smaps_rollup.txt"
        ))
        .expect("fixture parses");

        assert_eq!(summary.rss_kib, 12_000);
        assert_eq!(summary.pss_kib, 8_000);
        assert_eq!(summary.pss_anon_kib, 5_500);
        assert_eq!(summary.pss_file_kib, 2_400);
        assert_eq!(summary.pss_shmem_kib, 100);
        assert_eq!(summary.private_kib(), 6_200);
        assert_eq!(summary.anonymous_kib, 5_600);
    }

    #[test]
    fn smaps_parser_aggregates_full_smaps_fixture() {
        let summary = parse_smaps(include_str!("../../../tests/fixtures/proc/smaps.txt"))
            .expect("fixture parses");

        assert_eq!(summary.rss_kib, 14);
        assert_eq!(summary.pss_kib, 9);
        assert_eq!(summary.private_kib(), 8);
        assert_eq!(summary.anonymous_kib, 6);
    }

    #[test]
    fn smaps_parser_rejects_malformed_recognized_fields() {
        assert!(parse_smaps("Rss: nope kB\n").is_err());
        assert!(parse_smaps("Rss: 1 MB\n").is_err());
        assert!(parse_smaps("VmFlags: rd wr\n").is_err());
        assert!(parse_smaps("Rss: 18446744073709551615 kB\nRss: 1 kB\n").is_err());
    }
}
