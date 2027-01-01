#!/usr/bin/env python3
"""Rerun workflows whose failures all stem from a hosted runner shortage.

GitHub cancels a job that it cannot assign to a hosted runner, which happens to macOS jobs when
GitHub is short of them, and annotates it "The job was not acquired by Runner of type hosted even
after multiple attempts". Nothing in the change caused that, so the run is retried, a bounded
number of times. A run that also has a real failure, or was cancelled for another reason such as
a newer push, is left alone.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from typing import Any, Sequence

SHORTAGE_MARKER = "was not acquired by Runner"
FAILED = {"failure", "cancelled", "timed_out", "startup_failure"}
# Jobs that only summarize others. They fail whenever a job they need was cancelled.
SUMMARY_JOBS = {"test results"}


def never_ran(job: dict[str, Any]) -> bool:
    """A job GitHub gave no runner has none and ran no step.

    A job of a fork's pull request can print the shortage message as its own annotation. It ran
    steps on a runner to do so, so this keeps it from earning reruns.
    """
    return not job.get("runner_id") and not job.get("steps")


def missing_installer_input(job: dict[str, Any], errors: list[str], starved: list[str]) -> bool:
    """An installer can start even when a matrix job never got a runner."""
    if job["conclusion"] != "failure" or len(errors) != 1:
        return False
    failed_steps = [
        step["name"] for step in job.get("steps", []) if step.get("conclusion") in FAILED
    ]
    error = errors[0].partition("\n")[0].rstrip()

    def missing(artifact: str, producer: str, step: str) -> bool:
        return (
            producer in starved
            and failed_steps == [step]
            and error == f"Unable to download artifact(s): Artifact not found for name: {artifact}"
        )

    if job["name"] == "package desktop installers macOS":
        for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
            for prefix, producer in (("archive", "package"), ("native-window", "build desktop")):
                artifact = f"{prefix}-{target}"
                if missing(artifact, f"{producer} {target}", f"Download {artifact}"):
                    return True
        return False

    # Windows and older runs have one installer job per target.
    prefix = "package desktop installer "
    if not job["name"].startswith(prefix):
        return False
    target = job["name"].removeprefix(prefix)
    return missing(f"archive-{target}", f"package {target}", "Download the matching CLI archive")


def decide(
    jobs: Sequence[dict[str, Any]],
    annotations: dict[int, list[str]],
    attempt: int,
    max_attempts: int,
) -> tuple[bool, str]:
    """Whether to rerun the failed jobs, and why."""
    starved = []
    other_failures = []
    for job in jobs:
        if job.get("conclusion") not in FAILED or job["name"] in SUMMARY_JOBS:
            continue
        if never_ran(job) and any(
            SHORTAGE_MARKER in message for message in annotations.get(job["id"], [])
        ):
            starved.append(job["name"])
        else:
            other_failures.append(job)
    for job in other_failures:
        if not missing_installer_input(job, annotations.get(job["id"], []), starved):
            return False, f"{job['name']} failed for another reason ({job['conclusion']})"
    if not starved:
        return False, "no job was left without a runner"
    if attempt >= max_attempts:
        return False, f"attempt {attempt} of {max_attempts}: giving up on {', '.join(starved)}"
    return True, f"attempt {attempt}: no runner for {', '.join(starved)}"


def gh_json(*arguments: str) -> Any:
    output = subprocess.run(
        ("gh", "api", *arguments), check=True, capture_output=True, text=True
    ).stdout
    return json.loads(output)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--run-id", type=int, required=True)
    parser.add_argument("--attempt", type=int, required=True)
    parser.add_argument("--max-attempts", type=int, default=5)
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()
    run = f"repos/{arguments.repository}/actions/runs/{arguments.run_id}"
    pages = gh_json(
        "--paginate", "--slurp", f"{run}/attempts/{arguments.attempt}/jobs?per_page=100"
    )
    jobs = [job for page in pages for job in page["jobs"]]
    annotations = {
        job["id"]: [
            annotation["message"]
            for annotation in gh_json(
                f"repos/{arguments.repository}/check-runs/{job['id']}/annotations"
            )
            if annotation["annotation_level"] == "failure"
        ]
        for job in jobs
        if job.get("conclusion") in FAILED
    }
    rerun, reason = decide(jobs, annotations, arguments.attempt, arguments.max_attempts)
    print(reason)
    if rerun and not arguments.dry_run:
        subprocess.run(("gh", "api", "-X", "POST", f"{run}/rerun-failed-jobs"), check=True)
        print("requested a rerun of the failed jobs")
    return 0


if __name__ == "__main__":
    sys.exit(main())
