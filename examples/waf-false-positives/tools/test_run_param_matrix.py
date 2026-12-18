import contextlib
import importlib.util
import io
import json
import pathlib
import ssl
import sys
import tempfile
import types
import unittest
import urllib.error
from unittest import mock
from urllib.parse import parse_qsl, urlsplit


SCRIPT = pathlib.Path(__file__).with_name("run_param_matrix.py")
SPEC = importlib.util.spec_from_file_location("run_param_matrix", SCRIPT)
matrix = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(matrix)


class Response:
    status = 200

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False


def form_keys(encoded):
    return [key for key, _ in parse_qsl(encoded)]


def form_values(encoded):
    return [value for _, value in parse_qsl(encoded)]


def invoke_cli(args):
    stdout = io.StringIO()
    with mock.patch.object(sys, "argv", ["run_param_matrix.py", *args]):
        with contextlib.redirect_stdout(stdout):
            matrix.main()
    return stdout.getvalue().strip()


class ParamMatrixTests(unittest.TestCase):
    def test_ranges_are_inclusive(self):
        items = list(matrix.requests(3, 4, 10, 12, "clean", "query"))
        self.assertEqual([item[0] for item in items], [3, 4])
        for _uri, path, body in items:
            self.assertEqual(form_keys(urlsplit(path).query), ["p10", "p11", "p12"])
            self.assertIsNone(body)

    def test_large_range_is_lazy(self):
        work = matrix.requests(1, 20000, 1, 2000, "attack", "both")
        self.assertIsInstance(work, types.GeneratorType)
        first = next(work)
        self.assertEqual(first[0], 1)
        self.assertEqual(len(parse_qsl(urlsplit(first[1]).query)), 2000)
        self.assertEqual(len(parse_qsl(first[2].decode())), 2000)

    def test_parameter_placement_query_body_and_both(self):
        query_item = next(matrix.requests(1, 1, 1, 3, "clean", "query"))
        self.assertEqual(form_keys(urlsplit(query_item[1]).query), ["p1", "p2", "p3"])
        self.assertIsNone(query_item[2])

        body_item = next(matrix.requests(1, 1, 1, 3, "clean", "body"))
        self.assertEqual(urlsplit(body_item[1]).query, "")
        self.assertEqual(form_keys(body_item[2].decode()), ["p1", "p2", "p3"])

        both_item = next(matrix.requests(1, 1, 1, 3, "clean", "both"))
        self.assertEqual(form_keys(urlsplit(both_item[1]).query), ["p1", "p2", "p3"])
        self.assertEqual(form_keys(both_item[2].decode()), ["p1", "p2", "p3"])
        self.assertEqual(urlsplit(both_item[1]).query, both_item[2].decode())

    def test_attack_payloads_cycle_deterministically(self):
        first = list(matrix.requests(1, 3, 1, 7, "attack", "query"))
        second = list(matrix.requests(1, 3, 1, 7, "attack", "query"))
        self.assertEqual(first, second)

        first_values = form_values(urlsplit(first[0][1]).query)
        expected = [matrix.ATTACK_VALUES[i % len(matrix.ATTACK_VALUES)] for i in range(7)]
        self.assertEqual(first_values, expected)

        second_uri_values = form_values(urlsplit(first[1][1]).query)
        self.assertEqual(second_uri_values[0], matrix.ATTACK_VALUES[1 % len(matrix.ATTACK_VALUES)])
        self.assertGreater(len(set(first_values + second_uri_values)), 1)

    def test_clean_phase_carries_no_attack_payload(self):
        item = next(matrix.requests(1, 1, 1, 10, "clean", "both"))
        values = form_values(urlsplit(item[1]).query) + form_values(item[2].decode())
        self.assertTrue(values)
        self.assertEqual(set(values), {"ordinary account status"})
        for attack in matrix.ATTACK_VALUES:
            self.assertNotIn(attack, values)

    def test_connection_error_is_jsonl_result_and_run_continues(self):
        def opener(request, timeout, context):
            if "/waf-fp/uri2" in request.full_url:
                raise urllib.error.URLError("connection refused in test")
            return Response()

        with tempfile.TemporaryDirectory() as directory:
            output = pathlib.Path(directory) / "matrix.jsonl"
            args = [
                "--target", "http://waf.test",
                "--phase", "clean",
                "--uri-start", "1",
                "--uri-end", "3",
                "--param-start", "1",
                "--param-end", "2",
                "--concurrency", "2",
                "--output", str(output),
            ]
            with mock.patch.object(matrix.urllib.request, "urlopen", side_effect=opener):
                summary = invoke_cli(args)
            rows = [json.loads(line) for line in output.read_text(encoding="utf-8").splitlines()]

        self.assertEqual(len(rows), 3)
        by_uri = {row["uri"]: row for row in rows}
        self.assertEqual(by_uri[1]["status"], 200)
        self.assertIsNone(by_uri[1]["error"])
        self.assertIsNone(by_uri[2]["status"])
        self.assertIn("connection refused in test", by_uri[2]["error"])
        self.assertEqual(by_uri[3]["status"], 200)
        self.assertIsNone(by_uri[3]["error"])
        self.assertEqual(summary, "phase=clean location=query passed=2 blocked=0 errors=1")

    def test_http_block_status_is_blocked_not_error(self):
        def opener(request, timeout, context):
            if "/waf-fp/uri2" in request.full_url:
                raise urllib.error.HTTPError(request.full_url, 403, "Forbidden", {}, None)
            return Response()

        with tempfile.TemporaryDirectory() as directory:
            output = pathlib.Path(directory) / "matrix.jsonl"
            args = [
                "--target", "http://waf.test",
                "--phase", "attack",
                "--uri-start", "1",
                "--uri-end", "2",
                "--param-start", "1",
                "--param-end", "1",
                "--output", str(output),
            ]
            with mock.patch.object(matrix.urllib.request, "urlopen", side_effect=opener):
                summary = invoke_cli(args)
            rows = [json.loads(line) for line in output.read_text(encoding="utf-8").splitlines()]

        by_uri = {row["uri"]: row for row in rows}
        self.assertEqual(by_uri[2]["status"], 403)
        self.assertIsNone(by_uri[2]["error"])
        self.assertEqual(summary, "phase=attack location=query passed=1 blocked=1 errors=0")

    def test_insecure_disables_certificate_verification(self):
        contexts = []

        def opener(request, timeout, context):
            contexts.append(context)
            return Response()

        with tempfile.TemporaryDirectory() as directory:
            base_args = [
                "--target", "https://waf.test",
                "--phase", "clean",
                "--uri-start", "1",
                "--uri-end", "1",
                "--param-start", "1",
                "--param-end", "1",
            ]
            with mock.patch.object(matrix.urllib.request, "urlopen", side_effect=opener):
                invoke_cli(base_args + ["--output", str(pathlib.Path(directory) / "secure.jsonl")])
                invoke_cli(base_args + ["--insecure", "--output", str(pathlib.Path(directory) / "insecure.jsonl")])

        self.assertEqual(len(contexts), 2)
        secure, insecure = contexts
        self.assertEqual(secure.verify_mode, ssl.CERT_REQUIRED)
        self.assertTrue(secure.check_hostname)
        self.assertEqual(insecure.verify_mode, ssl.CERT_NONE)
        self.assertFalse(insecure.check_hostname)


if __name__ == "__main__":
    unittest.main()
