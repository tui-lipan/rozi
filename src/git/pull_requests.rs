//! GitHub work status, fetched on the repository host independently of checkout operations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{command, worktrees};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum WorkStatus {
    Open,
    Draft,
    Merged,
    Closed,
    Passed,
    Failed,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PullRequestStatus {
    pub number: u64,
    pub status: WorkStatus,
}

/// Keyed by the host's checkout path. An error means status is unavailable, not that no PR exists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct WorktreeStatuses {
    pub checkouts: BTreeMap<String, PullRequestStatus>,
    /// The branch each checkout in `checkouts` had when its pull request was found, by the same
    /// path. Lets a reader drop a result its checkout has since switched away from.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub branches: BTreeMap<String, String>,
    pub unavailable: bool,
    pub error: Option<String>,
    pub retryable: bool,
}

/// Each server's status worker retains at most eight repositories, including failed lookups.
#[derive(Default)]
pub(crate) struct StatusCache {
    entries: Vec<CacheEntry>,
}

struct CacheEntry {
    path: PathBuf,
    time: Instant,
    local: Vec<u8>,
    value: WorktreeStatuses,
}

impl StatusCache {
    pub fn get(&mut self, cwd: &Path, refresh: bool) -> WorktreeStatuses {
        self.get_with(cwd, refresh, fetch)
    }

    fn get_with(
        &mut self,
        cwd: &Path,
        refresh: bool,
        fetch: impl FnOnce(
            &Path,
            &[worktrees::WorktreeInfo],
            &BTreeMap<&str, Head<'_>>,
        ) -> Result<WorktreeStatuses, String>,
    ) -> WorktreeStatuses {
        self.lookup_with(cwd, refresh, fetch)
            .unwrap_or_else(|error| WorktreeStatuses {
                unavailable: true,
                retryable: transient_error(&error),
                error: Some(error),
                ..Default::default()
            })
    }

    fn lookup_with(
        &mut self,
        cwd: &Path,
        refresh: bool,
        fetch: impl FnOnce(
            &Path,
            &[worktrees::WorktreeInfo],
            &BTreeMap<&str, Head<'_>>,
        ) -> Result<WorktreeStatuses, String>,
    ) -> Result<WorktreeStatuses, String> {
        let trees = worktrees::list(cwd)?;
        let key = trees
            .first()
            .map(|tree| PathBuf::from(&tree.path))
            .unwrap_or_else(|| cwd.to_path_buf());
        if !has_hosted_remote(cwd)? {
            return Ok(WorktreeStatuses::default());
        }
        let refs = command::checked(
            cwd,
            &[
                "for-each-ref".into(),
                "--format=%(refname:strip=2)%00%(objectname)%00%(push:remotename)%00%(upstream:remotename)%00%(upstream:remoteref)".into(),
                "refs/heads/".into(),
            ],
            command::WORKTREE_LIST_TIMEOUT,
        )?;
        // Exits 1 when unset, which leaves Git's default push mode.
        let push_default = command::run(
            cwd,
            &["config".into(), "--get".into(), "push.default".into()],
            command::WORKTREE_LIST_TIMEOUT,
        )?
        .stdout;
        let push_default = String::from_utf8_lossy(&push_default).trim().to_string();
        let refs = String::from_utf8_lossy(&refs).into_owned();
        let push_urls = push_urls(cwd, &refs)?;
        let local = serde_json::to_vec(&(&trees, &refs, &push_default, &push_urls))
            .map_err(|e| e.to_string())?;
        let previous = self
            .entries
            .iter()
            .find(|entry| entry.path == key && entry.local == local);
        if let Some(entry) = previous {
            let ttl = if entry.value.unavailable && entry.value.retryable {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(60)
            };
            // Manual refreshes must fetch even immediately after a completed lookup.
            if !refresh && entry.time.elapsed() < ttl {
                return Ok(entry.value.clone());
            }
        }
        let heads = parse_heads(&refs, &push_default, &push_urls);
        let value = fetch(cwd, &trees, &heads).unwrap_or_else(|error| {
            let mut value = previous
                .map(|entry| entry.value.clone())
                .unwrap_or_default();
            value.unavailable = true;
            value.retryable = transient_error(&error);
            value.error = Some(error);
            value
        });
        self.entries.retain(|entry| entry.path != key);
        self.entries.insert(
            0,
            CacheEntry {
                path: key,
                time: Instant::now(),
                local,
                value: value.clone(),
            },
        );
        self.entries.truncate(8);
        Ok(value)
    }
}

/// How often a repository someone is looking at is read again. Its GitHub status is cached for a
/// minute by [`StatusCache`]; this bounds only the local Git reads that decide whether that cache
/// still describes the checkouts.
const LOOKUP_REFRESH: Duration = Duration::from_secs(15);

/// The pull requests of the repositories a viewer has on screen, kept current on this host.
///
/// Asking never waits on GitHub: [`Self::want`] says which repositories matter now and
/// [`Self::results`] answers with what the last lookups found, while a worker of its own refreshes
/// them in the background. Nothing is fetched for a repository nobody asked about, and nothing at
/// all once the wanted set is empty. Dropping it stops the worker.
pub(crate) struct Lookup {
    shared: Arc<LookupShared>,
}

struct LookupShared {
    state: Mutex<LookupState>,
    wake: Condvar,
}

#[derive(Default)]
struct LookupState {
    wanted: Vec<String>,
    /// Counts changes to `wanted`, so the worker hears of one even when nothing is due.
    generation: u64,
    results: BTreeMap<String, WorktreeStatuses>,
    stopped: bool,
}

/// Where a [`Lookup`] reads repositories from.
trait Source: Send + 'static {
    /// Lets go of whatever it keeps for repositories no longer in `wanted`.
    fn forget_unwanted(&mut self, wanted: &[String]);
    fn fetch(&mut self, repository: &Path) -> WorktreeStatuses;
}

/// The worker's next job: the repositories due a lookup, and the whole wanted set.
struct Due {
    repositories: Vec<String>,
    wanted: Vec<String>,
}

impl Lookup {
    /// `on_change` hears every repository's latest statuses whenever one of them changed.
    pub(crate) fn start(
        on_change: impl Fn(BTreeMap<String, WorktreeStatuses>) + Send + 'static,
    ) -> Self {
        Self::start_with(RepositoryCaches::default(), on_change)
    }

    fn start_with(
        mut source: impl Source,
        on_change: impl Fn(BTreeMap<String, WorktreeStatuses>) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(LookupShared {
            state: Mutex::new(LookupState::default()),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("rozi-pull-requests".into())
            .spawn(move || {
                let mut refreshed: BTreeMap<String, Instant> = BTreeMap::new();
                let mut generation = 0;
                while let Some(due) = worker.next_due(&mut refreshed, &mut generation) {
                    source.forget_unwanted(&due.wanted);
                    let mut changed = false;
                    for repository in due.repositories {
                        let statuses = source.fetch(Path::new(&repository));
                        refreshed.insert(repository.clone(), Instant::now());
                        let mut state = worker.state.lock().unwrap();
                        if state.wanted.contains(&repository)
                            && state.results.get(&repository) != Some(&statuses)
                        {
                            state.results.insert(repository, statuses);
                            changed = true;
                        }
                    }
                    if changed {
                        on_change(worker.state.lock().unwrap().results.clone());
                    }
                }
            });
        if spawned.is_err() {
            shared.state.lock().unwrap().stopped = true;
        }
        Self { shared }
    }

    /// The repositories, by any checkout's path, whose pull requests matter now. An empty set stops
    /// all lookups until one is wanted again.
    pub(crate) fn want(&self, mut repositories: Vec<String>) {
        repositories.sort();
        repositories.dedup();
        let mut state = self.shared.state.lock().unwrap();
        if state.wanted != repositories {
            state
                .results
                .retain(|repository, _| repositories.contains(repository));
            state.wanted = repositories;
            state.generation = state.generation.wrapping_add(1);
            self.shared.wake.notify_all();
        }
    }

    /// The latest statuses of the wanted repositories that have been looked up.
    pub(crate) fn results(&self) -> BTreeMap<String, WorktreeStatuses> {
        self.shared.state.lock().unwrap().results.clone()
    }
}

impl LookupShared {
    /// Waits until a wanted repository is due or the wanted set has changed since `generation`.
    /// `None` once stopped.
    fn next_due(
        &self,
        refreshed: &mut BTreeMap<String, Instant>,
        generation: &mut u64,
    ) -> Option<Due> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stopped {
                return None;
            }
            refreshed.retain(|repository, _| state.wanted.contains(repository));
            let repositories: Vec<String> = state
                .wanted
                .iter()
                .filter(|repository| {
                    refreshed
                        .get(*repository)
                        .is_none_or(|at| at.elapsed() >= LOOKUP_REFRESH)
                })
                .cloned()
                .collect();
            if !repositories.is_empty() || state.generation != *generation {
                *generation = state.generation;
                return Some(Due {
                    repositories,
                    wanted: state.wanted.clone(),
                });
            }
            let wait = refreshed
                .values()
                .map(|at| LOOKUP_REFRESH.saturating_sub(at.elapsed()))
                .min()
                .unwrap_or(LOOKUP_REFRESH);
            state = self.wake.wait_timeout(state, wait).unwrap().0;
        }
    }
}

/// A [`StatusCache`] for each wanted repository. One shared cache keeps eight repositories, which
/// suits a server answering whichever repository its panes are in, but a lookup that refreshes every
/// repository it watches in turn would evict each one just before reading it again, and so ask
/// GitHub on every pass once it watches more than eight.
#[derive(Default)]
struct RepositoryCaches(BTreeMap<String, StatusCache>);

impl RepositoryCaches {
    fn get(
        &mut self,
        repository: &Path,
        fetch: impl FnOnce(
            &Path,
            &[worktrees::WorktreeInfo],
            &BTreeMap<&str, Head<'_>>,
        ) -> Result<WorktreeStatuses, String>,
    ) -> WorktreeStatuses {
        self.0
            .entry(repository.to_string_lossy().into_owned())
            .or_default()
            .get_with(repository, false, fetch)
    }
}

impl Source for RepositoryCaches {
    fn forget_unwanted(&mut self, wanted: &[String]) {
        self.0.retain(|repository, _| wanted.contains(repository));
    }

    fn fetch(&mut self, repository: &Path) -> WorktreeStatuses {
        self.get(repository, fetch)
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stopped = true;
        self.shared.wake.notify_all();
    }
}

/// Retry transport failures and busy workers, but do not repeatedly retry missing tools,
/// authentication, permission errors, or an absent repository.
pub(crate) fn transient_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "timed out",
        "timeout",
        "connection",
        "network",
        "temporary",
        "temporarily",
        "pending",
        "resolve host",
        "tls",
        "http 500",
        "http 429",
        "unexpected eof",
        "http 502",
        "http 503",
        "http 504",
        "rate limit",
    ]
    .iter()
    .any(|word| error.contains(word))
}

/// A local branch's commit and the remote branch most likely to hold its PR: the head branch and,
/// when the push remote's URL names one, the owner of the head repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Head<'a> {
    oid: &'a str,
    pr_branch: &'a str,
    owner: Option<&'a str>,
}

/// Whether any remote is hosted somewhere a pull request could live. Without one, `gh` has no
/// repository to ask, and the checkouts have no pull requests rather than unknown ones.
pub(super) fn has_hosted_remote(cwd: &Path) -> Result<bool, String> {
    let remotes = command::checked(
        cwd,
        &["remote".into(), "-v".into()],
        command::WORKTREE_LIST_TIMEOUT,
    )?;
    Ok(String::from_utf8_lossy(&remotes)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .any(|url| url_owner(url).is_some()))
}

/// The URL `git push` uses for each push remote named in `for-each-ref` output, honoring
/// `pushurl` and URL rewriting. A remote Git cannot resolve has no entry.
fn push_urls(cwd: &Path, refs: &str) -> Result<BTreeMap<String, String>, String> {
    let remotes: std::collections::BTreeSet<&str> = refs
        .lines()
        .filter_map(|line| line.split('\0').nth(2))
        .filter(|remote| !remote.is_empty())
        .collect();
    let mut urls = BTreeMap::new();
    for remote in remotes {
        let output = command::run(
            cwd,
            &[
                "remote".into(),
                "get-url".into(),
                "--push".into(),
                remote.into(),
            ],
            command::WORKTREE_LIST_TIMEOUT,
        )?;
        let url = String::from_utf8_lossy(&output.stdout);
        if let Some(url) = url.lines().next().filter(|_| output.status == Some(0)) {
            urls.insert(remote.to_string(), url.trim().to_string());
        }
    }
    Ok(urls)
}

/// Parses `for-each-ref` lines of branch, commit, push remote, upstream remote, and upstream ref.
///
/// This infers the PR branch rather than resolving `@{push}`, which `push.default=simple` leaves
/// unset for a branch renamed with `git push -u origin local:remote`. A branch that pushes to the
/// remote it tracks is matched by its upstream branch unless `push.default` is `current` or
/// `matching`. A triangular branch that pulls from one remote and pushes to another is matched by
/// its own name.
fn parse_heads<'a>(
    refs: &'a str,
    push_default: &str,
    push_urls: &'a BTreeMap<String, String>,
) -> BTreeMap<&'a str, Head<'a>> {
    let renames = !matches!(push_default, "current" | "matching");
    refs.lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let branch = fields.next()?;
            let oid = fields.next()?;
            let push_remote = fields.next().unwrap_or("");
            let upstream_remote = fields.next().unwrap_or("");
            let upstream = fields
                .next()
                .and_then(|upstream| upstream.strip_prefix("refs/heads/"))
                .filter(|upstream| !upstream.is_empty());
            let pr_branch = upstream
                .filter(|_| renames && push_remote == upstream_remote)
                .unwrap_or(branch);
            let owner = push_urls.get(push_remote).and_then(|url| url_owner(url));
            Some((
                branch,
                Head {
                    oid,
                    pr_branch,
                    owner,
                },
            ))
        })
        .collect()
}

/// The owner segment of a hosted remote URL, `owner` in `https://host/owner/repo.git` or
/// `git@host:owner/repo.git`. Local paths name no host and so no owner.
pub(super) fn url_owner(url: &str) -> Option<&str> {
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => {
            let (host, path) = url.split_once(':')?;
            if host.contains('/') {
                return None;
            }
            path
        }
    };
    let mut segments = path.trim_end_matches('/').rsplit('/');
    segments.next().filter(|repo| !repo.is_empty())?;
    segments.next().filter(|owner| !owner.is_empty())
}

fn query(branches: &[&str], heads: &BTreeMap<&str, Head<'_>>) -> String {
    let mut query =
        String::from("query($owner:String!,$name:String!){repository(owner:$owner,name:$name){");
    for (index, branch) in branches.iter().enumerate() {
        let head = heads.get(branch).map(|head| head.oid);
        let branch = heads.get(branch).map_or(*branch, |head| head.pr_branch);
        // JSON string escaping is also GraphQL string escaping; branch names are never query code.
        let branch = serde_json::to_string(branch).expect("serialize branch");
        query.push_str(&format!(
            "b{index}:pullRequests(headRefName:{branch},first:10,orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{{id number state isDraft isCrossRepository headRefOid headRepositoryOwner{{login}}}}}}"
        ));
        if let Some(head) = head {
            let head = serde_json::to_string(head).expect("serialize commit");
            query.push_str(&format!(
                "c{index}:object(oid:{head}){{... on Commit{{statusCheckRollup{{state}} associatedPullRequests(first:10){{nodes{{id mergeCommit{{oid}}}}}}}}}}"
            ));
        }
    }
    query.push_str("}}");
    query
}

fn fetch(
    cwd: &Path,
    trees: &[worktrees::WorktreeInfo],
    heads: &BTreeMap<&str, Head<'_>>,
) -> Result<WorktreeStatuses, String> {
    if !crate::platform::command::program_exists("gh") {
        return Err("Install gh on the session host to read PR status".into());
    }
    let branches: Vec<&str> = trees
        .iter()
        .filter_map(|tree| tree.branch.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if branches.is_empty() {
        return Ok(WorktreeStatuses::default());
    }
    let mut result = WorktreeStatuses::default();
    // Bound both query size and API cost for repositories with many checkouts.
    for (chunk_index, chunk) in branches.chunks(40).enumerate() {
        if chunk_index >= 8 {
            result.unavailable = true;
            break;
        }
        let data = repository_query(cwd, &query(chunk, heads))?;
        let repository = &data["data"]["repository"];
        for (index, branch) in chunk.iter().enumerate() {
            let nodes = repository[format!("b{index}")]["nodes"]
                .as_array()
                .ok_or("invalid GitHub status")?;
            let head = heads.get(branch);
            let commit = &repository[format!("c{index}")];
            let Some(status) = find_status(
                nodes,
                head.map(|head| head.oid),
                head.and_then(|head| head.owner),
                commit["statusCheckRollup"]["state"].as_str(),
                |local, pr| merged_includes(cwd, local, pr, commit),
            ) else {
                continue;
            };
            for tree in trees
                .iter()
                .filter(|tree| tree.branch.as_deref() == Some(branch))
            {
                result.checkouts.insert(tree.path.clone(), status.clone());
                result
                    .branches
                    .insert(tree.path.clone(), branch.to_string());
            }
        }
    }
    Ok(result)
}

/// Run a GraphQL query against the GitHub repository `gh` resolves for `cwd`, which receives it as
/// `$owner` and `$name`. The reply is returned only when it holds that repository and no errors.
fn repository_query(cwd: &Path, query: &str) -> Result<serde_json::Value, String> {
    let output = crate::platform::command::run_bounded_argv_command_with_env(
        "gh",
        &[
            "api".to_string(),
            "graphql".into(),
            "-F".into(),
            "owner={owner}".into(),
            "-F".into(),
            "name={repo}".into(),
            "-f".into(),
            format!("query={query}"),
        ],
        &[("GH_PROMPT_DISABLED".into(), "1".into())],
        Some(cwd),
        Duration::from_secs(10),
        1024 * 1024,
    )
    .map_err(|error| error.to_string())?;
    if output.timed_out {
        return Err("GitHub status timed out".into());
    }
    if output.status != Some(0) {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if error.is_empty() {
            "GitHub status unavailable".into()
        } else {
            error
        });
    }
    let data: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    if !data["data"]["repository"].is_object() || data.get("errors").is_some() {
        return Err(format!("GitHub status unavailable: {}", data["errors"]));
    }
    Ok(data)
}

/// Whether a merged pull request from `branch` ended at `tip`. A squash or rebase merge leaves no
/// ancestry for Git to find, and its pull request is then the only record that exactly these
/// commits were merged.
pub(super) fn merged_at_tip(cwd: &Path, branch: &str, tip: &str) -> Result<bool, String> {
    if !crate::platform::command::program_exists("gh") {
        return Err("gh is not installed on the session host".into());
    }
    // JSON string escaping is also GraphQL string escaping; branch names are never query code.
    let branch = serde_json::to_string(branch).map_err(|e| e.to_string())?;
    let data = repository_query(
        cwd,
        &format!(
            "query($owner:String!,$name:String!){{repository(owner:$owner,name:$name){{pullRequests(headRefName:{branch},states:MERGED,first:20,orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{{headRefOid}}}}}}}}"
        ),
    )?;
    let nodes = data["data"]["repository"]["pullRequests"]["nodes"]
        .as_array()
        .ok_or("invalid GitHub status")?;
    Ok(merged_head(nodes, tip))
}

fn merged_head(nodes: &[serde_json::Value], tip: &str) -> bool {
    nodes
        .iter()
        .any(|pr| pr["headRefOid"].as_str() == Some(tip))
}

/// A checkout can predate the final push. GitHub can identify the PR that introduced
/// its commit even when the final head was never fetched (including squash merges).
/// The merge result itself also has that association, but is not part of the PR branch.
fn merged_includes(
    cwd: &Path,
    local: &str,
    pr: &serde_json::Value,
    commit: &serde_json::Value,
) -> bool {
    if let Some(id) = pr["id"].as_str()
        && let Some(associated) = commit["associatedPullRequests"]["nodes"].as_array()
        && let Some(found) = associated
            .iter()
            .find(|node| node["id"].as_str() == Some(id))
    {
        return found["mergeCommit"]["oid"]
            .as_str()
            .is_some_and(|oid| oid != local);
    }

    // Keep the ancestry check local and only pass a full object ID from GitHub to Git.
    let Some(tip) = pr["headRefOid"]
        .as_str()
        .filter(|oid| oid.len() == local.len() && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
    else {
        return false;
    };
    command::run_with_env(
        cwd,
        &[
            "merge-base".into(),
            "--is-ancestor".into(),
            local.into(),
            tip.into(),
        ],
        &[("GIT_NO_LAZY_FETCH".into(), "1".into())],
        command::BROWSE_TIMEOUT,
    )
    .is_ok_and(|output| output.status == Some(0))
}

/// `owner` is the push remote's owner. Without one, only same-repository PRs count as pushed from
/// this checkout.
fn find_status(
    nodes: &[serde_json::Value],
    local_head: Option<&str>,
    owner: Option<&str>,
    checks: Option<&str>,
    merged_includes: impl Fn(&str, &serde_json::Value) -> bool,
) -> Option<PullRequestStatus> {
    nodes.iter().find_map(|pr| {
        let pushed_here = match owner {
            Some(owner) => pr["headRepositoryOwner"]["login"]
                .as_str()
                .is_some_and(|login| login.eq_ignore_ascii_case(owner)),
            None => pr["isCrossRepository"] == false,
        };
        let exact = local_head.is_some() && local_head == pr["headRefOid"].as_str();
        if !exact && !pushed_here {
            return None;
        }
        let status = match pr["state"].as_str()? {
            "MERGED" if exact || local_head.is_some_and(|oid| merged_includes(oid, pr)) => {
                WorkStatus::Merged
            }
            "CLOSED" if exact => WorkStatus::Closed,
            "OPEN" if pr["isDraft"] == true => WorkStatus::Draft,
            "OPEN" if !exact => WorkStatus::Open,
            "OPEN" => match checks {
                Some("SUCCESS") => WorkStatus::Passed,
                Some("FAILURE" | "ERROR") => WorkStatus::Failed,
                Some("PENDING" | "EXPECTED") => WorkStatus::Running,
                _ => WorkStatus::Open,
            },
            _ => return None,
        };
        Some(PullRequestStatus {
            number: pr["number"].as_u64()?,
            status,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) {
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        command::checked(repo, &args, command::WORKTREE_LIST_TIMEOUT).unwrap();
    }

    /// A repository whose remote is on GitHub, so its pull requests are looked up.
    fn github_repository() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(
            repo.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/owner/repo.git",
            ],
        );
        repo
    }

    /// A repository with no hosted remote has no pull requests to find, which is not a failed lookup.
    #[test]
    fn a_repository_without_a_hosted_remote_has_no_pull_requests() {
        if !crate::platform::command::program_exists("git") {
            return;
        }
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        let statuses = StatusCache::default().get_with(repo.path(), false, |_, _, _| {
            Err("no git remotes found".into())
        });
        assert_eq!(statuses, WorktreeStatuses::default());
    }

    /// Watching more repositories than one shared cache holds must not evict each before its next
    /// read: a second pass over nine unchanged repositories asks GitHub about none of them.
    #[test]
    fn watching_many_repositories_reuses_each_ones_cached_status() {
        if !crate::platform::command::program_exists("git") {
            return;
        }
        let repositories: Vec<_> = (0..9).map(|_| github_repository()).collect();
        let mut caches = RepositoryCaches::default();
        let fetches = std::cell::Cell::new(0);
        for _ in 0..2 {
            for repository in &repositories {
                caches.get(repository.path(), |_, _, _| {
                    fetches.set(fetches.get() + 1);
                    Ok(WorktreeStatuses::default())
                });
            }
        }
        assert_eq!(fetches.get(), 9);
    }

    /// A host looks up only what a viewer still has on screen, and forgets the rest.
    #[test]
    fn a_lookup_answers_only_for_the_repositories_still_wanted() {
        /// Reports each fetch, and what it keeps after being told what is still wanted.
        struct Recorder {
            fetched: std::sync::mpsc::Sender<PathBuf>,
            kept: std::sync::mpsc::Sender<Vec<String>>,
        }
        impl Source for Recorder {
            fn forget_unwanted(&mut self, wanted: &[String]) {
                self.kept.send(wanted.to_vec()).unwrap();
            }
            fn fetch(&mut self, repository: &Path) -> WorktreeStatuses {
                self.fetched.send(repository.to_path_buf()).unwrap();
                WorktreeStatuses::default()
            }
        }
        let (fetched, fetches) = std::sync::mpsc::channel();
        let (kept, keeps) = std::sync::mpsc::channel();
        let (changed, changes) = std::sync::mpsc::channel();
        let lookup = Lookup::start_with(Recorder { fetched, kept }, move |results| {
            changed.send(results).unwrap()
        });
        let wait = Duration::from_secs(5);
        lookup.want(vec!["/a".into()]);
        assert_eq!(fetches.recv_timeout(wait).unwrap(), PathBuf::from("/a"));
        let first = changes.recv_timeout(wait).unwrap();
        assert_eq!(first.keys().collect::<Vec<_>>(), ["/a"]);

        lookup.want(vec!["/b".into()]);
        assert!(
            !lookup.results().contains_key("/a"),
            "`/a` is no longer wanted"
        );
        assert_eq!(fetches.recv_timeout(wait).unwrap(), PathBuf::from("/b"));
        let second = changes.recv_timeout(wait).unwrap();
        assert_eq!(second.keys().collect::<Vec<_>>(), ["/b"]);

        lookup.want(Vec::new());
        assert!(lookup.results().is_empty());
        // The source lets go of everything as soon as nothing is wanted, not at its next fetch.
        let deadline = Instant::now() + wait;
        while keeps.recv_timeout(wait).unwrap() != Vec::<String>::new() {
            assert!(Instant::now() < deadline, "the source kept `/b`");
        }
        assert!(
            fetches.recv_timeout(Duration::from_millis(200)).is_err(),
            "nothing is looked up while nothing is wanted"
        );
    }

    fn parse_status(pr: &serde_json::Value, head: Option<&str>) -> Option<PullRequestStatus> {
        find_status(std::slice::from_ref(pr), head)
    }

    fn find_status(nodes: &[serde_json::Value], head: Option<&str>) -> Option<PullRequestStatus> {
        let checks = nodes
            .iter()
            .find(|pr| pr["headRefOid"].as_str() == head)
            .and_then(|pr| {
                pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"].as_str()
            });
        super::find_status(nodes, head, None, checks, |_, _| false)
    }

    fn pr(state: &str, draft: bool, ci: Option<&str>) -> serde_json::Value {
        serde_json::json!({"number":114,"state":state,"isDraft":draft,"headRefOid":"abc","isCrossRepository":false,
            "commits":{"nodes":[{"commit":{"statusCheckRollup":ci.map(|state| serde_json::json!({"state":state}))}}]}})
    }

    #[test]
    fn lifecycle_precedes_ci_and_unknown_checks_stay_open() {
        for (state, draft, ci, expected) in [
            ("MERGED", false, Some("FAILURE"), WorkStatus::Merged),
            ("CLOSED", false, Some("SUCCESS"), WorkStatus::Closed),
            ("OPEN", true, Some("SUCCESS"), WorkStatus::Draft),
            ("OPEN", false, Some("SUCCESS"), WorkStatus::Passed),
            ("OPEN", false, Some("ERROR"), WorkStatus::Failed),
            ("OPEN", false, Some("PENDING"), WorkStatus::Running),
            ("OPEN", false, None, WorkStatus::Open),
        ] {
            assert_eq!(
                parse_status(&pr(state, draft, ci), Some("abc"))
                    .unwrap()
                    .status,
                expected
            );
        }
    }

    #[test]
    fn branch_names_are_graphql_strings() {
        assert!(query(&["fix/a\"b"], &BTreeMap::new()).contains("headRefName:\"fix/a\\\"b\""));
    }

    const REFS: &str = "renamed\0abc\0origin\0origin\0refs/heads/feat/renamed\n\
                        same\0def\0origin\0origin\0refs/heads/same\n\
                        triangular\0fed\0myfork\0origin\0refs/heads/main\n\
                        local-only\0cab\0\0\0\n";

    fn urls() -> BTreeMap<String, String> {
        [
            ("origin", "https://github.com/tui-lipan/rozi.git"),
            ("myfork", "git@github.com:adam/rozi.git"),
        ]
        .map(|(remote, url)| (remote.to_string(), url.to_string()))
        .into()
    }

    fn pr_branch<'a>(heads: &BTreeMap<&str, Head<'a>>, branch: &str) -> &'a str {
        heads[branch].pr_branch
    }

    #[test]
    fn a_branch_renamed_on_its_push_remote_queries_its_upstream_branch() {
        let urls = urls();
        let heads = parse_heads(REFS, "", &urls);
        assert_eq!(pr_branch(&heads, "renamed"), "feat/renamed");
        assert_eq!(pr_branch(&heads, "same"), "same");
        assert_eq!(pr_branch(&heads, "local-only"), "local-only");
        let query = query(&["renamed", "local-only"], &heads);
        assert!(query.contains("b0:pullRequests(headRefName:\"feat/renamed\""));
        assert!(query.contains("c0:object(oid:\"abc\")"));
        assert!(query.contains("b1:pullRequests(headRefName:\"local-only\""));
    }

    #[test]
    fn a_triangular_branch_queries_its_own_name_on_the_push_remote() {
        let urls = urls();
        let heads = parse_heads(REFS, "", &urls);
        assert_eq!(pr_branch(&heads, "triangular"), "triangular");
        assert_eq!(heads["triangular"].owner, Some("adam"));
        assert_eq!(heads["renamed"].owner, Some("tui-lipan"));
        assert_eq!(heads["local-only"].owner, None);
    }

    #[test]
    fn current_and_matching_push_modes_publish_under_the_local_name() {
        let urls = urls();
        for mode in ["current", "matching"] {
            assert_eq!(
                pr_branch(&parse_heads(REFS, mode, &urls), "renamed"),
                "renamed"
            );
        }
        for mode in ["simple", "upstream"] {
            assert_eq!(
                pr_branch(&parse_heads(REFS, mode, &urls), "renamed"),
                "feat/renamed"
            );
        }
    }

    /// A squash merge is recognized only by the exact commit the pull request ended at: a branch
    /// pushed to after the merge, or reused for new work, is not merged.
    #[test]
    fn only_a_merged_pull_request_ending_at_the_tip_counts() {
        let nodes = [
            serde_json::json!({"headRefOid": "reused-later"}),
            serde_json::json!({"headRefOid": "dc754058"}),
        ];
        assert!(merged_head(&nodes, "dc754058"));
        assert!(!merged_head(&nodes, "pushed-after-merge"));
        assert!(!merged_head(&[], "dc754058"));
    }

    #[test]
    fn the_head_owner_comes_from_the_remote_push_url() {
        if !crate::platform::command::program_exists("git") {
            return;
        }
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| git(repo.path(), args);
        git(&["init", "-q"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/tui-lipan/rozi.git",
        ]);
        git(&[
            "config",
            "remote.origin.pushurl",
            "git@github.com:adam/rozi.git",
        ]);
        let refs = "feature\0abc\0origin\0origin\0refs/heads/main\n\
                    gone\0def\0missing\0\0\n";
        let urls = push_urls(repo.path(), refs).unwrap();
        assert_eq!(urls.keys().collect::<Vec<_>>(), ["origin"]);
        let heads = parse_heads(refs, "", &urls);
        assert_eq!(heads["feature"].owner, Some("adam"));
        assert_eq!(heads["gone"].owner, None);
    }

    #[test]
    fn only_hosted_remote_urls_name_an_owner() {
        for (url, owner) in [
            ("https://github.com/tui-lipan/rozi.git", Some("tui-lipan")),
            ("https://github.com/tui-lipan/rozi/", Some("tui-lipan")),
            ("ssh://git@github.com/adam/rozi", Some("adam")),
            ("git@github.com:adam/rozi.git", Some("adam")),
            ("github.com:adam/rozi", Some("adam")),
            ("../fork.git", None),
            ("/srv/git/owner/rozi.git", None),
            ("https://github.com/rozi", None),
        ] {
            assert_eq!(url_owner(url), owner, "{url}");
        }
    }

    #[test]
    fn a_known_push_owner_selects_its_own_pr_over_a_same_named_one() {
        let mut upstream = pr("OPEN", false, None);
        upstream["number"] = 120.into();
        upstream["headRefOid"] = "other".into();
        upstream["headRepositoryOwner"] = serde_json::json!({"login": "tui-lipan"});
        let mut fork = pr("OPEN", false, None);
        fork["number"] = 119.into();
        fork["headRefOid"] = "older".into();
        fork["isCrossRepository"] = true.into();
        fork["headRepositoryOwner"] = serde_json::json!({"login": "Adam"});
        let nodes = [upstream, fork];
        let status =
            super::find_status(&nodes, Some("new"), Some("adam"), None, |_, _| false).unwrap();
        assert_eq!(status.number, 119);
        let status =
            super::find_status(&nodes, Some("new"), Some("tui-lipan"), None, |_, _| false).unwrap();
        assert_eq!(status.number, 120);
        let status =
            super::find_status(&nodes, Some("older"), Some("tui-lipan"), None, |_, _| false)
                .unwrap();
        assert_eq!(status.number, 120, "newest PR wins once the commit matches");
        assert!(
            super::find_status(&nodes[..1], Some("new"), Some("adam"), None, |_, _| false)
                .is_none()
        );
    }

    #[test]
    fn an_unfetched_pr_head_can_match_the_checkout_through_github() {
        let mut merged = pr("MERGED", false, None);
        merged["id"] = "pr-id".into();
        let commit = serde_json::json!({
            "associatedPullRequests": {"nodes": [{"id":"pr-id", "mergeCommit":{"oid":"squash"}}]}
        });
        let status = |pr: &serde_json::Value, local: &str| {
            super::find_status(
                std::slice::from_ref(pr),
                Some(local),
                None,
                Some("FAILURE"),
                |oid, candidate| merged_includes(Path::new(""), oid, candidate, &commit),
            )
        };
        assert_eq!(
            status(&merged, "earlier").unwrap().status,
            WorkStatus::Merged
        );
        assert!(status(&merged, "squash").is_none());
        merged["id"] = "other-id".into();
        assert!(status(&merged, "earlier").is_none());
        merged["id"] = "pr-id".into();
        merged["isCrossRepository"] = true.into();
        assert!(status(&merged, "earlier").is_none());
        merged["isCrossRepository"] = false.into();
        merged["state"] = "CLOSED".into();
        assert!(status(&merged, "earlier").is_none());
    }

    #[test]
    fn a_merged_pr_includes_earlier_commits_but_not_new_or_diverged_work() {
        if !crate::platform::command::program_exists("git") {
            return;
        }
        let repo = github_repository();
        let cwd = repo.path();
        let commit = |message: &str| {
            git(
                cwd,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=t@example.com",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    message,
                ],
            );
            let oid = command::checked(
                cwd,
                &["rev-parse".into(), "HEAD".into()],
                command::WORKTREE_LIST_TIMEOUT,
            )
            .unwrap();
            String::from_utf8(oid).unwrap().trim().to_owned()
        };
        let earlier = commit("earlier");
        commit("middle");
        let tip = commit("final");
        let newer = commit("new work");
        git(cwd, &["checkout", "-q", "--detach", &earlier]);
        let diverged = commit("different work");
        let mut merged = pr("MERGED", false, None);
        merged["headRefOid"] = tip.into();
        let status = |head: &str| {
            super::find_status(
                std::slice::from_ref(&merged),
                Some(head),
                None,
                None,
                |local, pr| merged_includes(cwd, local, pr, &serde_json::Value::Null),
            )
        };
        assert_eq!(status(&earlier).map(|p| p.status), Some(WorkStatus::Merged));
        assert!(status(&newer).is_none());
        assert!(status(&diverged).is_none());
    }

    #[test]
    fn reused_branches_drop_terminal_prs_but_keep_open_and_draft_associations() {
        for state in ["MERGED", "CLOSED"] {
            let value = pr(state, false, Some("SUCCESS"));
            assert!(parse_status(&value, Some("new")).is_none());
            assert!(parse_status(&value, None).is_none());
            assert!(parse_status(&value, Some("abc")).is_some());
        }
        for (draft, expected) in [(false, WorkStatus::Open), (true, WorkStatus::Draft)] {
            assert_eq!(
                parse_status(&pr("OPEN", draft, Some("SUCCESS")), Some("new"))
                    .unwrap()
                    .status,
                expected
            );
        }
        // Without a local head commit the open PR is still associated.
        assert_eq!(
            parse_status(&pr("OPEN", false, Some("SUCCESS")), None)
                .unwrap()
                .status,
            WorkStatus::Open
        );
    }

    #[test]
    fn an_unrelated_terminal_pr_does_not_hide_a_matching_candidate() {
        for state in ["MERGED", "CLOSED"] {
            let terminal = pr(state, false, None);
            let mut open = pr("OPEN", false, Some("SUCCESS"));
            open["number"] = 113.into();
            open["headRefOid"] = "new".into();
            let nodes = [terminal, open];
            let status = find_status(&nodes, Some("new")).unwrap();
            assert_eq!(status.number, 113);
            assert_eq!(status.status, WorkStatus::Passed);
        }
        let mut fork = pr("OPEN", false, Some("SUCCESS"));
        fork["isCrossRepository"] = true.into();
        assert!(find_status(&[fork.clone()], Some("new")).is_none());
        assert_eq!(
            find_status(&[fork], Some("abc")).unwrap().status,
            WorkStatus::Passed
        );
    }
    #[test]
    fn forced_status_refresh_fetches_again_immediately_after_completion() {
        if !crate::platform::command::program_exists("git") {
            return;
        }
        let repo = github_repository();
        for failed in [false, true] {
            let mut cache = StatusCache::default();
            let calls = std::cell::Cell::new(0);
            cache
                .lookup_with(repo.path(), false, |_, _, _| {
                    calls.set(calls.get() + 1);
                    if failed {
                        Err("unexpected EOF".into())
                    } else {
                        Ok(WorktreeStatuses::default())
                    }
                })
                .unwrap();
            // Keep the entry within the former 500 ms window throughout bounded Git reads.
            cache.entries[0].time = Instant::now() + Duration::from_secs(60);
            let fresh = WorktreeStatuses {
                checkouts: [(
                    "checkout".into(),
                    PullRequestStatus {
                        number: 42,
                        status: WorkStatus::Passed,
                    },
                )]
                .into(),
                ..Default::default()
            };
            assert_eq!(
                cache
                    .lookup_with(repo.path(), true, |_, _, _| {
                        calls.set(calls.get() + 1);
                        Ok(fresh.clone())
                    })
                    .unwrap(),
                fresh
            );
            assert_eq!(calls.get(), 2, "forced refresh must execute the fetch");
            assert_eq!(
                cache
                    .lookup_with(repo.path(), false, |_, _, _| {
                        panic!("automatic refresh must reuse fresh results")
                    })
                    .unwrap(),
                fresh
            );
        }
    }

    #[test]
    fn failed_status_refresh_keeps_good_data_and_retries_without_waiting_a_minute() {
        if !crate::platform::command::program_exists("git") {
            return;
        }
        let repo = github_repository();
        let mut cache = StatusCache::default();
        let good = WorktreeStatuses {
            checkouts: [(
                "checkout".into(),
                PullRequestStatus {
                    number: 1,
                    status: WorkStatus::Passed,
                },
            )]
            .into(),
            ..Default::default()
        };
        assert_eq!(
            cache
                .lookup_with(repo.path(), false, |_, _, _| Ok(good.clone()))
                .unwrap(),
            good
        );
        cache.entries[0].time -= Duration::from_secs(61);
        let failed = cache
            .lookup_with(repo.path(), false, |_, _, _| {
                Err("connection timed out".into())
            })
            .unwrap();
        assert_eq!(failed.checkouts, good.checkouts);
        assert!(failed.unavailable && failed.retryable);
        cache.entries[0].time -= Duration::from_secs(2);
        assert_eq!(
            cache
                .lookup_with(repo.path(), false, |_, _, _| Ok(good.clone()))
                .unwrap(),
            good
        );
        cache
            .lookup_with(repo.path(), false, |_, _, _| {
                panic!("an automatic refresh must share the completed lookup")
            })
            .unwrap();
    }

    #[test]
    fn query_fetches_checks_once_per_local_head_outside_pr_candidates() {
        let query = query(
            &["feat/a", "feat/b"],
            &parse_heads(
                "feat/a\0abc\0\0\0\nfeat/b\0def\0\0\0\n",
                "",
                &BTreeMap::new(),
            ),
        );
        assert_eq!(query.matches("statusCheckRollup").count(), 2);
        assert_eq!(query.matches("associatedPullRequests").count(), 2);
        assert!(!query.contains("commits(last:"));
        assert!(query.contains("c0:object(oid:\"abc\")"));
        assert!(query.contains("first:10"));
    }

    #[test]
    fn only_recoverable_read_errors_are_retried() {
        for error in [
            "git timed out",
            "too many worktree requests are pending",
            "connection reset",
            "gh: HTTP 503",
            "HTTP 500: Internal Server Error",
            "gh: HTTP 429",
            "unexpected EOF",
        ] {
            assert!(transient_error(error), "{error}");
        }
        for error in [
            "not a git repository",
            "gh auth login",
            "git was not found",
            "permission denied",
            "HTTP 401: Bad credentials",
            "HTTP 403: Resource not accessible by integration",
        ] {
            assert!(!transient_error(error), "{error}");
        }
    }
}
