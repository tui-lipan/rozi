import unittest

from tools.ci.retry_runner_shortage import decide

STARVED = (
    "The job was not acquired by Runner of type hosted even after multiple attempts"
)


def job(identifier, name, conclusion, ran=None):
    ran = conclusion != "cancelled" if ran is None else ran
    return {
        "id": identifier,
        "name": name,
        "conclusion": conclusion,
        "runner_id": 7 if ran else 0,
        "steps": [{"name": "Set up job"}] if ran else [],
    }


class DecideTests(unittest.TestCase):
    def test_reruns_jobs_left_without_a_runner(self):
        jobs = [
            job(1, "ubuntu-latest", "success"),
            job(2, "macos-latest", "cancelled"),
            job(3, "desktop macos-latest", "cancelled"),
            job(4, "test results", "failure"),
            job(5, "sign verified release", "skipped"),
        ]
        rerun, reason = decide(jobs, {2: [STARVED], 3: ["x", STARVED]}, attempt=1, max_attempts=5)
        self.assertTrue(rerun, reason)
        self.assertIn("macos-latest, desktop macos-latest", reason)

    def test_installer_missing_the_archive_of_a_starved_package(self):
        target = "aarch64-apple-darwin"
        package = job(1, f"package {target}", "cancelled")
        installer = job(2, f"package desktop installer {target}", "failure")
        download = {"name": "Download the matching CLI archive", "conclusion": "failure"}
        installer["steps"].append(download)
        missing = f"Unable to download artifact(s): Artifact not found for name: archive-{target}"
        annotations = {1: [STARVED], 2: [missing + "\n        Please ensure that ..."]}
        # Job order in the API response need not follow the dependency graph.
        jobs = [installer, package]
        rerun, reason = decide(jobs, annotations, attempt=1, max_attempts=5)
        self.assertTrue(rerun, reason)
        self.assertFalse(decide(jobs, annotations, attempt=5, max_attempts=5)[0])

        for case, producer, consumer, errors in (
            ("other target", dict(package, name="package x86_64-apple-darwin"), installer, [missing]),
            ("other archive", package, installer, [missing + "-other"]),
            ("other step", package, dict(installer, steps=[dict(download, name="Build")]), [missing]),
            ("another error", package, installer, [missing, "build failed"]),
            ("cancelled", package, dict(installer, conclusion="cancelled"), [missing]),
        ):
            with self.subTest(case=case):
                rerun, reason = decide([producer, consumer], {1: [STARVED], 2: errors}, 1, 5)
                self.assertFalse(rerun, reason)

    def test_mac_installer_requires_the_exact_missing_input_and_starved_producer(self):
        arm, intel = "aarch64-apple-darwin", "x86_64-apple-darwin"
        for target, other in ((arm, intel), (intel, arm)):
            for prefix, producer in (("archive", "package"), ("native-window", "build desktop")):
                with self.subTest(target=target, prefix=prefix):
                    artifact = f"{prefix}-{target}"
                    installer = job(2, "package desktop installers macOS", "failure")
                    installer["steps"].append(
                        {"name": f"Download {artifact}", "conclusion": "failure"}
                    )
                    missing = f"Unable to download artifact(s): Artifact not found for name: {artifact}"
                    errors = {1: [STARVED], 2: [missing]}
                    jobs = [job(1, f"{producer} {target}", "cancelled"), installer]
                    self.assertTrue(decide(jobs, errors, 1, 5)[0])
                    self.assertFalse(decide(jobs, {1: [STARVED], 2: [missing + "-other"]}, 1, 5)[0])
                    jobs[0]["name"] = f"{producer} {other}"
                    self.assertFalse(decide(jobs, errors, 1, 5)[0])

    def test_leaves_real_failures_and_superseded_runs_alone(self):
        for other in (
            job(3, "windows-latest", "failure"),
            job(3, "windows-latest", "cancelled"),  # a newer push cancelled the run
            job(3, "windows-latest", "timed_out"),
        ):
            jobs = [job(2, "macos-latest", "cancelled"), other]
            rerun, reason = decide(jobs, {2: [STARVED]}, attempt=1, max_attempts=5)
            self.assertFalse(rerun, reason)
            self.assertIn("windows-latest", reason)

    def test_ignores_a_job_that_ran_and_printed_the_shortage_message(self):
        jobs = [job(2, "macos-latest", "failure", ran=True)]
        rerun, reason = decide(jobs, {2: [STARVED]}, attempt=1, max_attempts=5)
        self.assertFalse(rerun, reason)

    def test_stops_after_the_last_attempt(self):
        jobs = [job(2, "macos-latest", "cancelled")]
        self.assertTrue(decide(jobs, {2: [STARVED]}, attempt=4, max_attempts=5)[0])
        self.assertFalse(decide(jobs, {2: [STARVED]}, attempt=5, max_attempts=5)[0])

    def test_does_nothing_for_a_green_run(self):
        self.assertFalse(decide([job(1, "a", "success")], {}, attempt=1, max_attempts=5)[0])


if __name__ == "__main__":
    unittest.main()
