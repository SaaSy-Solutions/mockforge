import importlib.util
import pathlib
import unittest
from urllib.parse import parse_qsl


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


class ParamMatrixTests(unittest.TestCase):
    def test_inclusive_ranges_generate_the_same_uri_and_param_names_per_pass(self):
        clean = matrix.build_request("http://example.test", 7, 10, 12, "clean")
        attack = matrix.build_request("http://example.test", 7, 10, 12, "attack")
        self.assertEqual(clean.full_url.split("?", 1)[0], attack.full_url.split("?", 1)[0])
        self.assertEqual([k for k, _ in parse_qsl(clean.full_url.split("?", 1)[1])],
                         [k for k, _ in parse_qsl(attack.full_url.split("?", 1)[1])])
        self.assertEqual([k for k, _ in parse_qsl(clean.data.decode())],
                         [k for k, _ in parse_qsl(attack.data.decode())])
        self.assertIn("param-matrix-clean-7", clean.get_header("X-waf-fp-case"))
        self.assertIn("param-matrix-attack-7", attack.get_header("X-waf-fp-case"))
        self.assertEqual(list(matrix.params(10, 12, "x")), [("p10", "x"), ("p11", "x"), ("p12", "x")])

    def test_sends_one_request_at_a_time_for_the_requested_uri_range(self):
        seen = []

        def opener(request, timeout):
            seen.append((request.full_url, timeout))
            return Response()

        outcomes = list(matrix.run("http://example.test", 3, 4, 1, 2, "clean", opener))
        self.assertEqual(outcomes, [(3, 200), (4, 200)])
        self.assertEqual(len(seen), 2)
        self.assertIn("/waf-fp/uri3?", seen[0][0])
        self.assertIn("/waf-fp/uri4?", seen[1][0])


if __name__ == "__main__":
    unittest.main()
