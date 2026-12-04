use std::ffi::OsString;
use std::path::{Component, Path};

use crate::session::protocol::GitDiffPatches;

use super::command::{self, BROWSE_TIMEOUT};

const MAX_PATCH_BYTES: usize = 256 * 1024;

pub(crate) fn read(root: &Path, path: &Path) -> Result<GitDiffPatches, String> {
    let relative = path
        .strip_prefix(root)
        .ok()
        .filter(|path| {
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
        })
        .and_then(Path::to_str)
        .filter(|_| root.is_absolute())
        .ok_or("The file is outside the Git tree")?;
    let prefix = command::checked(
        root,
        &["rev-parse", "--show-prefix"].map(OsString::from),
        BROWSE_TIMEOUT,
    )?;
    let prefix = std::str::from_utf8(&prefix).map_err(|_| "Unsupported repository path")?;
    let relative = if cfg!(windows) {
        relative.replace('\\', "/")
    } else {
        relative.to_owned()
    };
    let repository_path = format!("{}{relative}", prefix.strip_suffix('\n').unwrap_or(prefix));

    let mut staged = tracked_patch(root, &repository_path, &["--cached"])?;
    // A conflicted path has no single staged version; its combined diff is the unstaged patch.
    if staged.starts_with("* Unmerged path ") {
        staged.clear();
    }
    let unstaged = tracked_patch(root, &repository_path, &[])?;
    // Only diff against the null device after Git identifies the exact path as an untracked file.
    // A staged deletion can have an untracked replacement at the same path.
    let untracked_paths = command::checked(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            "--",
        ]
        .into_iter()
        .map(OsString::from)
        .chain([literal_pathspec(&repository_path)])
        .collect::<Vec<_>>(),
        BROWSE_TIMEOUT,
    )?;
    let untracked = if untracked_paths
        .split(|byte| *byte == 0)
        .any(|entry| entry == repository_path.as_bytes())
    {
        patch(
            root,
            &["--no-index"],
            ["/dev/null".into(), path.as_os_str().to_owned()],
        )?
    } else {
        String::new()
    };
    if staged.len() + unstaged.len() + untracked.len() > MAX_PATCH_BYTES {
        return Err("The Git diff is too large to display".into());
    }
    Ok(GitDiffPatches {
        staged,
        unstaged,
        untracked,
    })
}

fn tracked_patch(root: &Path, repository_path: &str, options: &[&str]) -> Result<String, String> {
    let renames = [
        "diff",
        "--no-relative",
        "--no-ext-diff",
        "--no-textconv",
        "-M",
        "--name-status",
        "--diff-filter=R",
        "-z",
    ]
    .into_iter()
    .chain(options.iter().copied())
    .map(OsString::from)
    .collect::<Vec<_>>();
    let renames = command::checked(root, &renames, BROWSE_TIMEOUT)?;
    let mut records = renames.split(|byte| *byte == 0);
    let mut paths = vec![literal_pathspec(repository_path)];
    while let (Some(_status), Some(source), Some(destination)) =
        (records.next(), records.next(), records.next())
    {
        if destination == repository_path.as_bytes() {
            let source =
                std::str::from_utf8(source).map_err(|_| "Unsupported rename source path")?;
            paths.push(literal_pathspec(source));
            break;
        }
    }
    patch(root, options, paths)
}

fn literal_pathspec(path: &str) -> OsString {
    format!(":(top,literal){path}").into()
}

fn patch(
    root: &Path,
    options: &[&str],
    paths: impl IntoIterator<Item = OsString>,
) -> Result<String, String> {
    let args = [
        "--no-pager",
        "diff",
        "--patch",
        "--no-relative",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "-M",
    ]
    .into_iter()
    .chain(options.iter().copied())
    .chain(["--"])
    .map(OsString::from)
    .chain(paths)
    .collect::<Vec<_>>();
    let output = command::run(root, &args, BROWSE_TIMEOUT)?;
    match output.status {
        Some(0) => (),
        // `--no-index` exits 1 both for a difference and for a path it could not access.
        Some(1) if options.contains(&"--no-index") && !output.stdout.is_empty() => (),
        _ => {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(error
                .lines()
                .next()
                .unwrap_or("Git could not read the diff")
                .to_owned());
        }
    }
    if output.stdout.len() > MAX_PATCH_BYTES {
        return Err("The Git diff is too large to display".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_vanished_untracked_file_is_an_error_not_an_empty_patch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.txt");
        let read = || {
            patch(
                dir.path(),
                &["--no-index"],
                ["/dev/null".into(), path.as_os_str().to_owned()],
            )
        };
        assert!(read().is_err());
        fs::write(&path, "").unwrap();
        assert!(read().unwrap().contains("new file mode"));
    }

    #[test]
    fn index_worktree_and_untracked_patches_keep_their_own_changes() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| {
            // Fixture setup includes Git writes and process startup on shared CI runners.
            let setup_timeout = std::time::Duration::from_secs(15);
            command::checked(
                root,
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                setup_timeout,
            )
            .unwrap_or_else(|error| {
                panic!("git {args:?} failed while setting up the diff test: {error}")
            });
        };
        let old = "old [file]";
        let new = "nested/new [file]";
        git(&["init", "-q"]);
        fs::write(root.join(old), "original\n").unwrap();
        git(&["add", "--", old]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ]);

        fs::write(root.join(old), "staged\n").unwrap();
        git(&["add", "--", old]);
        fs::write(root.join(old), "original\n").unwrap();
        let patches = read(root, &root.join(old)).unwrap();
        assert!(patches.staged.contains("+staged"));
        assert!(patches.unstaged.contains("+original"));
        assert!(patches.untracked.is_empty());

        git(&["add", "--", old]);
        fs::create_dir(root.join("nested")).unwrap();
        git(&["mv", "--", old, new]);
        fs::write(root.join(new), "edited after rename\n").unwrap();
        let patches = read(&root.join("nested"), &root.join(new)).unwrap();
        assert!(
            patches.staged.contains("rename from old [file]"),
            "{}",
            patches.staged
        );
        assert!(patches.staged.contains("rename to nested/new [file]"));
        assert!(patches.unstaged.contains("+edited after rename"));

        git(&["mv", "--", new, old]);
        git(&["rm", "-f", "--", old]);
        fs::write(root.join(old), "recreated\n").unwrap();
        let patches = read(root, &root.join(old)).unwrap();
        assert!(patches.staged.contains("deleted file mode"));
        assert!(
            patches.untracked.contains("+recreated"),
            "{}",
            patches.untracked
        );
    }
}
