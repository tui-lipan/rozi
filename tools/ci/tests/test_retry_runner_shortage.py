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
