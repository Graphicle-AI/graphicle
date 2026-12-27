import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, Project


class ProjectWaitTests(unittest.TestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability", timeout=30.0)
        self.project = Project(self.client, "project-1")

    def test_returns_completed_job_even_when_deadline_elapses_during_final_poll(self):
        # Poll begins before deadline (10.0 < 15.0); the response arrives after
        # deadline (15.1 >= 15.0) carrying a finished job record.
        clock = iter([10.0, 10.5, 15.1])
        completed = {"id": "job-1", "state": "complete", "result": {"answer": "done"}}

        with patch("graphicle_sdk.client.time.monotonic", side_effect=lambda: next(clock)), patch(
            "graphicle_sdk.client.time.sleep"
        ) as sleep_mock, patch.object(self.project, "job", return_value=completed) as job_mock:
            result = self.project.wait("job-1", timeout=5.0)

        self.assertEqual(result, completed)
        job_mock.assert_called_once_with("job-1", timeout=4.5)
        sleep_mock.assert_not_called()

    def test_returns_failed_job_even_when_deadline_elapses_during_final_poll(self):
        clock = iter([100.0, 100.2, 101.0])
        failed = {"id": "job-2", "state": "failed", "error": "model error"}

        with patch("graphicle_sdk.client.time.monotonic", side_effect=lambda: next(clock)), patch(
            "graphicle_sdk.client.time.sleep"
        ) as sleep_mock, patch.object(self.project, "job", return_value=failed):
            result = self.project.wait("job-2", timeout=1.0)

        self.assertEqual(result, failed)
        sleep_mock.assert_not_called()

    def test_times_out_when_job_stays_pending_past_deadline(self):
        clock = iter([20.0, 20.1, 21.5])
        running = {"id": "job-3", "state": "running"}

        with patch("graphicle_sdk.client.time.monotonic", side_effect=lambda: next(clock)), patch(
            "graphicle_sdk.client.time.sleep"
        ) as sleep_mock, patch.object(self.project, "job", return_value=running):
            with self.assertRaises(TimeoutError):
                self.project.wait("job-3", timeout=1.0)

        sleep_mock.assert_not_called()

    def test_polls_with_backoff_until_job_finishes(self):
        clock = iter([0.0, 0.0, 0.1, 0.2, 0.3])
        states = [
            {"id": "job-4", "state": "queued"},
            {"id": "job-4", "state": "complete", "result": {"ok": True}},
        ]

        with patch("graphicle_sdk.client.time.monotonic", side_effect=lambda: next(clock)), patch(
            "graphicle_sdk.client.time.sleep"
        ) as sleep_mock, patch.object(self.project, "job", side_effect=states):
            result = self.project.wait("job-4", timeout=5.0, interval=0.25)

        self.assertEqual(result, states[1])
        sleep_mock.assert_called_once_with(0.05)

    def test_propagates_http_errors_and_converts_deadline_transport_errors(self):
        clock = iter([0.0, 0.1, 2.0])
        with patch("graphicle_sdk.client.time.monotonic", side_effect=lambda: next(clock)), patch.object(
            self.project, "job", side_effect=GraphicleError(None, "timed out")
        ):
            with self.assertRaises(TimeoutError):
                self.project.wait("job-5", timeout=1.0)

        clock = iter([0.0, 0.1, 2.0])
        with patch("graphicle_sdk.client.time.monotonic", side_effect=lambda: next(clock)), patch.object(
            self.project, "job", side_effect=GraphicleError(500, "server error")
        ):
            with self.assertRaises(GraphicleError) as ctx:
                self.project.wait("job-5", timeout=1.0)
        self.assertEqual(ctx.exception.status, 500)

    def test_zero_timeout_checks_once_and_returns_a_finished_job(self):
        for timeout in (0, 0.0):
            for state in ("complete", "failed", "cancelled"):
                finished = {"id": "job-7", "state": state}
                with self.subTest(timeout=timeout, state=state), patch(
                    "graphicle_sdk.client.time.sleep"
                ) as sleep_mock, patch.object(self.client, "request", return_value=finished) as request:
                    self.assertEqual(self.project.wait("job-7", timeout=timeout), finished)
                request.assert_called_once()
                # The request keeps the client's own timeout: zero is no time for a request.
                self.assertIsNone(request.call_args.kwargs["timeout"])
                sleep_mock.assert_not_called()

    def test_zero_timeout_raises_for_a_pending_job_after_one_check(self):
        for state in ("queued", "running"):
            with self.subTest(state=state), patch("graphicle_sdk.client.time.sleep") as sleep_mock, patch.object(
                self.project, "job", return_value={"id": "job-8", "state": state}
            ) as job_mock:
                with self.assertRaises(TimeoutError):
                    self.project.wait("job-8", timeout=0)
            job_mock.assert_called_once_with("job-8")
            sleep_mock.assert_not_called()

    def test_zero_timeout_reports_a_failed_request_as_it_is(self):
        with patch.object(self.project, "job", side_effect=GraphicleError(None, "refused")):
            with self.assertRaises(GraphicleError):
                self.project.wait("job-9", timeout=0)

    def test_answer_with_zero_timeout_returns_a_replayed_answer(self):
        finished = {"id": "job-10", "state": "complete", "result": {"answer": "Friday"}}
        with patch.object(self.project, "enqueue", return_value={"id": "job-10"}), patch.object(
            self.project, "job", return_value=finished
        ):
            self.assertEqual(self.project.answer("When do we ship?", timeout=0), {"answer": "Friday"})

    def test_rejects_boolean_and_invalid_timeout_or_interval(self):
        for bad_timeout in (True, False, -1.0, float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                self.project.wait("job-6", timeout=bad_timeout)
        for bad_interval in (True, False, 0.0, -0.1, float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                self.project.wait("job-6", interval=bad_interval)

    def test_answer_rejects_invalid_timeout_before_enqueuing(self):
        with patch.object(self.project, "enqueue") as enqueue_mock:
            for bad_timeout in (True, -1.0, float("nan"), float("inf"), "5"):
                with self.subTest(timeout=bad_timeout), self.assertRaisesRegex(
                    ValueError, "timeout must be finite and non-negative"
                ):
                    self.project.answer("question", timeout=bad_timeout)

        enqueue_mock.assert_not_called()

    def test_observe_rejects_invalid_timeout_before_enqueuing(self):
        with patch.object(self.project, "enqueue") as enqueue_mock:
            for bad_timeout in (True, -1.0, float("nan"), float("inf"), "5", None):
                with self.subTest(timeout=bad_timeout), self.assertRaisesRegex(
                    ValueError, "timeout must be finite and non-negative"
                ):
                    self.project.observe("connector-1", timeout=bad_timeout)

        enqueue_mock.assert_not_called()


if __name__ == "__main__":
    unittest.main()
