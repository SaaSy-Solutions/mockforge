"""Tests for origin.py's streamed media bodies and CRS rule 953120 (#79).

Run: python3 -m unittest discover -s examples/waf-false-positives/tools -p test_origin.py -v
"""

import http.client
import importlib.util
import pathlib
import re
import unittest

SCRIPT = pathlib.Path(__file__).with_name("origin.py")
SPEC = importlib.util.spec_from_file_location("origin", SCRIPT)
origin = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(origin)

# RESPONSE-953-DATA-LEAKAGES-PHP.conf, rule 953120, as shipped in the stock images.
CRS_33_953120 = re.compile(rb"<\?(?!xml)")
CRS_4_953120 = re.compile(rb"(?i)<\?(?:=|php)?\s+")
# The 3.3 rule's chained exclusion, copied verbatim. origin.MEDIA_SIGNATURES must match it.
CRS_33_953120_EXCLUSION = (rb"(?:\x1f\x8b\x08|\b(?:(?:i(?:nterplay|hdr|d3)|m(?:ovi|thd)|r(?:ar!|iff)|"
                           rb"(?:ex|jf)if|f(?:lv|ws)|varg|cws)\b|gif)|B(?:%pdf|\.ra)\b|^wOF[F2])")


def crs_33_fires(body):
    return bool(CRS_33_953120.search(body)) and not re.search(CRS_33_953120_EXCLUSION, body)


class StreamBodies(unittest.TestCase):
    def test_exclusion_is_the_crs_pattern(self):
        self.assertEqual(origin.MEDIA_SIGNATURES.pattern, CRS_33_953120_EXCLUSION)

    def test_file_25_media_bodies_never_hold_a_php_open_tag(self):
        bodies = {
            "video-segment": b"".join(origin.video_segment_pieces()),
            "progressive-download": b"".join(origin.progressive_download_pieces()),
            "range": origin.segment("waf-fp-range", origin.SEGMENT_SIZE),
        }
        for name, body in bodies.items():
            with self.subTest(name):
                self.assertNotIn(b"<?", body)
                self.assertIsNone(CRS_4_953120.search(body))

    def test_segment_has_no_question_mark_byte(self):
        # Without the byte, "<?" cannot form across a chunk boundary either.
        for i in range(64):
            self.assertNotIn(b"?", origin.segment("seed-%d" % i, 65536))

    def test_sizes_are_unchanged(self):
        self.assertEqual([len(p) for p in origin.video_segment_pieces()], [16384] * 72)
        self.assertEqual([len(p) for p in origin.progressive_download_pieces()], [8192] * 160)
        self.assertEqual([len(p) for p in origin.video_segment_pieces(php_tag=True)], [16384] * 72)
        self.assertEqual([len(p) for p in origin.progressive_download_pieces(php_tag=True)], [8192] * 160)

    def test_file_30_bodies_fire_953120_on_both_versions(self):
        for name, pieces in (("video-segment", origin.video_segment_pieces(php_tag=True)),
                             ("progressive-download", origin.progressive_download_pieces(php_tag=True))):
            body = b"".join(pieces)
            with self.subTest(name):
                self.assertEqual(body.index(b"<?"), origin.PHP_TAG_AT)
                self.assertEqual(body.count(b"<?"), 1)
                self.assertTrue(crs_33_fires(body))
                # The stock image inspects at most 1 MB (SecResponseBodyLimit, ProcessPartial).
                self.assertTrue(crs_33_fires(body[:1048576]))
                self.assertTrue(CRS_4_953120.search(body))


class Routes(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.port = origin.serve()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()

    def fetch(self, method, path):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        conn.request(method, path)
        resp = conn.getresponse()
        body = resp.read()
        conn.close()
        return resp, body

    def test_stream_routes(self):
        cases = (
            ("/waf-fp/stream/video-segment?gap_ms=0", 1179648, False),
            ("/waf-fp/stream/progressive-download?gap_ms=0", 1310720, False),
            ("/waf-fp/stream/php-tag/video-segment?gap_ms=0", 1179648, True),
            ("/waf-fp/stream/php-tag/progressive-download?gap_ms=0", 1310720, True),
        )
        for path, size, tagged in cases:
            with self.subTest(path):
                resp, body = self.fetch("GET", path)
                self.assertEqual(resp.status, 200)
                self.assertEqual(resp.getheader("Content-Type"), "video/mp4")
                self.assertEqual(len(body), size)
                self.assertEqual(b"<?" in body, tagged)

    def test_head_sends_no_body(self):
        resp, body = self.fetch("HEAD", "/waf-fp/stream/php-tag/video-segment")
        self.assertEqual(resp.status, 200)
        self.assertEqual(resp.getheader("Content-Type"), "video/mp4")
        self.assertEqual(body, b"")


if __name__ == "__main__":
    unittest.main()
