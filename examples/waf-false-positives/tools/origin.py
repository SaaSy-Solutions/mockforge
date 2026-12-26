#!/usr/bin/env python3
"""The origin behind the WAF for the response-side files of the pack.

Usage: python3 tools/origin.py [--port 8000] [--host 127.0.0.1]

Serves the responses that 24-response-rules.k6.yaml, 25-streaming.k6.yaml and
30-streaming-php-tag-bytes.k6.yaml need: ordinary pages whose content trips WAF rules
that inspect RESPONSES (a Java tutorial, a page that quotes error messages, a
directory listing, a feed that streams...). Every path is answered with what
a real backend would send, so a WAF block on one of them is a false positive.

Start it behind the WAF you test:

    python3 tools/origin.py --port 8000
    mockforge bench --conformance --conformance-custom checks/24-response-rules.k6.yaml \\
      --target https://your-waf.example.com --output results/24

Any other path answers 200 with an empty body, so the origin can also stand in
for the backend of the request-side files (tools/crs_verify.py uses it that
way). Only the Python standard library is needed.
"""

import argparse
import hashlib
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

SEGMENT_SIZE = 65536

# --------------------------------------------------------------------------
# Response bodies. Ordinary content a real site serves.
# --------------------------------------------------------------------------

JAVA_TUTORIAL = """<!doctype html>
<html>
<head><title>A first servlet</title></head>
<body>
<h1>A first servlet</h1>
<p>Save this as <code>HelloServlet.java</code> under <code>src/main/java</code>:</p>
<pre>
package com.example.shop;

import java.io.IOException;
import javax.servlet.http.HttpServlet;
import javax.servlet.http.HttpServletRequest;
import javax.servlet.http.HttpServletResponse;

public class HelloServlet extends HttpServlet {
    protected void doGet(HttpServletRequest request, HttpServletResponse response)
            throws IOException {
        response.setContentType("text/html;charset=UTF-8");
        response.getWriter().println("&lt;p&gt;Hello from the shop&lt;/p&gt;");
    }
}
</pre>
<p>The servlet writes one paragraph. Map it to <code>/hello</code> in web.xml.</p>
</body>
</html>
"""

JAVA_STACK_TRACE_DOC = """<!doctype html>
<html>
<head><title>Reading a stack trace</title></head>
<body>
<h1>Reading a stack trace</h1>
<p>A stack trace lists the call that failed first. This one says that a name was null:</p>
<pre>
Exception in thread "main" java.lang.NullPointerException: Cannot invoke "String.length()" because "name" is null
    at com.example.shop.OrderService.total(OrderService.java:42)
    at com.example.shop.Main.main(Main.java:9)
</pre>
<p>The first <code>at</code> line is where it went wrong; the ones below it are the callers.</p>
</body>
</html>
"""

ERROR_ARTICLE = """<!doctype html>
<html>
<head><title>What the status page errors mean</title></head>
<body>
<h1>What the status page errors mean</h1>
<p>These database messages come from the vendor, not from our code:</p>
<ul>
<li>MySQL, when a query has a typo: <code>You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near &#39;FROM orders&#39;</code></li>
<li>MySQL, when the connection is refused: <code>Warning: mysqli_connect(): (HY000/1045): Access denied for user &#39;shop&#39;@&#39;10.0.0.4&#39; (using password: YES)</code></li>
<li>SQL Server, when two tables are compared wrongly: <code>Syntax error in string in query expression &#39;... = &#39;</code></li>
<li>Oracle, when a statement is cut off: <code>ORA-00933: SQL command not properly ended</code></li>
</ul>
<p>None of them is caused by a visitor. Copy the exact line into the incident ticket.</p>
</body>
</html>
"""

DIRECTORY_LISTING = """<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 3.2 Final//EN">
<html>
<head><title>Index of /backups</title></head>
<body>
<h1>Index of /backups</h1>
<pre><img src="/icons/blank.gif" alt="Icon "> <a href="?C=N;O=D">Name</a>                    <a href="?C=M;O=A">Last modified</a>       <a href="?C=S;O=A">Size</a>  <a href="?C=D;O=A">Description</a><hr><img src="/icons/back.gif" alt="[DIR]"> <a href="/">Parent Directory</a>                                                                -
<img src="/icons/compressed.gif" alt="[   ]"> <a href="shop-2026-12-01.tar.gz">shop-2026-12-01.tar.gz</a>      2026-12-01 02:00  1.4M
<img src="/icons/compressed.gif" alt="[   ]"> <a href="shop-2026-12-02.tar.gz">shop-2026-12-02.tar.gz</a>      2026-12-02 02:00  1.4M
<hr></pre>
</body>
</html>
"""

PHP_STATUS = """<!doctype html>
<html>
<head><title>phpinfo()</title><meta name="ROBOTS" content="NOINDEX,NOFOLLOW,NOARCHIVE" /></head>
<body>
<h1>PHP Version 7.4.33</h1>
<table><tr><td>System</td><td>Linux web-01 5.15.0 x86_64</td></tr>
<tr><td>extension_dir</td><td>/usr/lib/php/20190902</td></tr></table>
<p>This page is what <code>phpinfo()</code> prints on web-01.</p>
</body>
</html>
"""

PHP_TUTORIAL = """<!doctype html>
<html>
<head><title>Saving a form with PHP</title></head>
<body>
<h1>Saving a form with PHP</h1>
<p>The name comes from the POST body:</p>
<pre>&lt;?php
$name = trim($_POST['name'] ?? '');
if ($name === '') {
    echo "Please fill in your name.";
}
?&gt;</pre>
<p><code>trim</code> removes the spaces at both ends before the name is stored.</p>
</body>
</html>
"""

IIS_DOC = """<!doctype html>
<html>
<head><title>Where IIS keeps the site</title></head>
<body>
<h1>Where IIS keeps the site</h1>
<p>The default site lives under <code>C:\\inetpub\\wwwroot</code> and the logs under
<code>C:\\inetpub\\logs\\LogFiles</code>. Copy the release into <code>wwwroot</code> and restart the pool.</p>
</body>
</html>
"""

ASPNET_ERROR = """<!doctype html>
<html>
<head><title>Runtime Error</title></head>
<body>
<h1>Server Error in '/' Application.</h1>
<p><i>Object reference not set to an instance of an object.</i></p>
<p><b>Description: </b>An unhandled exception occurred during the execution of the current web request.</p>
<pre>[NullReferenceException: Object reference not set to an instance of an object.]
   Shop.OrderService.total() +42
   Shop.Controllers.OrderController.Details(Int32 id) in C:\\inetpub\\wwwroot\\Shop\\Controllers\\OrderController.cs:17</pre>
<p><b>Version Information:</b> Microsoft .NET Framework Version:4.8.4770.0; ASP.NET Version:4.8.4770.0.</p>
</body>
</html>
"""

WEBSHELL_TRAINING = """<!doctype html>
<html>
<head><title>What a web shell looks like</title></head>
<body>
<h1>What a web shell looks like</h1>
<p>Security awareness, module 3. A web shell is a small file an attacker drops on a server.
The classic PHP one is three lines long:</p>
<pre>&lt;?php
if (isset($_REQUEST['cmd'])) {
    system($_REQUEST['cmd']);
}
?&gt;</pre>
<p>If you find a file like this, do not open it in a browser. Report it.</p>
</body>
</html>
"""

RUBY_TUTORIAL = """<!doctype html>
<html>
<head><title>Nil in Ruby</title></head>
<body>
<h1>Nil in Ruby</h1>
<p>Calling a method on nil stops the program with this page:</p>
<pre>NoMethodError: undefined method `total' for nil:NilClass

    order.total
          ^^^^^^
  from orders.rb:12:in `sum'
</pre>
<p>Use <code>&amp;.</code> to skip the call when the order is missing: <code>order&amp;.total</code>.</p>
</body>
</html>
"""

LOG_VIEWER = """web-01 2026-12-08 03:11:02 PHP Fatal error:  Allowed memory size of 134217728 bytes exhausted (tried to allocate 20480 bytes) in /srv/shop/src/Pdf.php on line 88
web-01 2026-12-08 03:11:04 PHP Warning:  mysqli_connect(): (HY000/1045): Access denied for user 'shop'@'10.0.0.4' (using password: YES) in /srv/shop/config/db.php on line 3
web-02 2026-12-08 03:12:40 Traceback (most recent call last):
web-02 2026-12-08 03:12:40   File "/srv/report/run.py", line 12, in &lt;module&gt;
"""

JSON_ECHO = ('{"query":"select a seat from the map","script":"use the <script> tag to load app.js",'
             '"html":"<b>Union Station</b>","status":"alert"}')

# Prose for the streamed pages and events (same kind as the request-side files).
NOTES = [
    "select a type, then alert the team",
    "meet at Union Station, then select a seat from the map",
    "drop off the package at the front desk",
    "update: the script for the school play is ready",
    "insert tab A into slot B",
    "delete old photos or archive them",
    "1 or 2 items per order",
    "O'Brien's order -- ship by Friday",
    "type=alert shows a yellow banner",
    "exec summary is in the shared folder",
]


def segment(seed, size):
    """Deterministic high-entropy bytes: what a compressed video frame looks like.

    No byte is "?", so no "<?" can appear anywhere in a body built from these
    pieces, even across a chunk boundary. Random bytes carry "<?" about once in
    every 64 KB, and CRS rule 953120 ("PHP source code leakage") matches it in any
    response body a WAF inspects: a WAF that inspects video/mp4 flagged the 1.2 MB
    segment for it (#79). The bytes that do trip it are served on purpose under
    /waf-fp/stream/php-tag/ (php_tag_segment, file 30)."""
    return hashlib.shake_256(seed.encode()).digest(size).replace(b"?", b"\xbf")


# What CRS 953120 looks for, as a PHP open tag ("<?php " matches both the 3.3 and
# the 4.x pattern), and where the php-tag bodies carry it.
PHP_TAG = b"<?php "
PHP_TAG_AT = 1024


def php_tag_segment(seed, size):
    """segment(), with PHP_TAG at PHP_TAG_AT: compressed-video-like bytes that CRS
    953120 matches, early enough for a WAF that inspects only the start of a body."""
    data = segment(seed, size)
    return data[:PHP_TAG_AT] + PHP_TAG + data[PHP_TAG_AT + len(PHP_TAG):]


# CRS 3.3's 953120 does not fire when the body also holds one of these media or
# archive signatures (the second half of its chain). Random bytes hold one now
# and then ("fws" in the progressive download), so the php-tag bodies drop them.
MEDIA_SIGNATURES = re.compile(rb"(?:\x1f\x8b\x08|\b(?:(?:i(?:nterplay|hdr|d3)|m(?:ovi|thd)|r(?:ar!|iff)|"
                              rb"(?:ex|jf)if|f(?:lv|ws)|varg|cws)\b|gif)|B(?:%pdf|\.ra)\b|^wOF[F2])")


def _pieces(seed, size, count, php_tag):
    pieces = [segment("%s-%d" % (seed, i), size) for i in range(count)]
    if not php_tag:
        return pieces
    pieces[0] = php_tag_segment("%s-0" % seed, size)
    body = b"".join(pieces)
    while True:
        hit = MEDIA_SIGNATURES.search(body)
        if not hit:
            break
        body = body[:hit.start()] + b"\xbf" + body[hit.start() + 1:]
    return [body[i:i + size] for i in range(0, len(body), size)]


def video_segment_pieces(php_tag=False):
    """The 1.2 MB video segment: 72 chunks of 16 KB."""
    return _pieces("waf-fp-video", 16384, 72, php_tag)


def progressive_download_pieces(php_tag=False):
    """The 1.3 MB progressive download: 160 pieces of 8 KB."""
    return _pieces("waf-fp-progressive", 8192, 160, php_tag)


def json_event(seq, text):
    body = '{"seq":%d,"message":"%s"}' % (seq, text.replace('"', '\\"'))
    return "id: %d\nevent: note\ndata: %s\n\n" % (seq, body)


def html_article():
    parts = ["<!doctype html>\n<html>\n<head><title>Shipping notes</title></head>\n<body>\n<h1>Shipping notes</h1>\n"]
    for i in range(2000):
        parts.append("<p class=\"note\" data-id=\"%d\">Note %d: %s. %s.</p>\n" % (i, i, NOTES[i % 10], NOTES[(i + 3) % 10]))
    parts.append("</body>\n</html>\n")
    return "".join(parts)


def pieces_of(text, size):
    data = text.encode()
    return [data[i:i + size] for i in range(0, len(data), size)]


# --------------------------------------------------------------------------
# The server
# --------------------------------------------------------------------------

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "waf-fp-origin/1.0"
    sys_version = ""

    def log_message(self, fmt, *args):
        pass

    # -- request plumbing ---------------------------------------------------

    def _drain(self):
        """Read and discard the request body (Content-Length or chunked)."""
        left = int(self.headers.get("Content-Length") or 0)
        while left > 0:
            chunk = self.rfile.read(min(left, 65536))
            if not chunk:
                break
            left -= len(chunk)
        if (self.headers.get("Transfer-Encoding") or "").lower() == "chunked":
            while True:
                size = int(self.rfile.readline().split(b";")[0] or b"0", 16)
                self.rfile.read(size + 2)
                if size == 0:
                    break

    def _head(self, status, ctype, length, extra=()):
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        for name, value in extra:
            self.send_header(name, value)
        if length is None:
            # Open-ended: chunked framing, and the connection ends with the body.
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.close_connection = True
        else:
            self.send_header("Content-Length", str(length))
        self.end_headers()

    def _static(self, status, ctype, body, extra=(), send_body=True):
        body = body.encode() if isinstance(body, str) else body
        self._head(status, ctype, len(body), extra)
        if send_body:
            self.wfile.write(body)

    def _stream(self, ctype, pieces, gap_ms=0, extra=(), send_body=True):
        self._head(200, ctype, None, extra)
        if not send_body:
            return
        for piece in pieces:
            self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
            self.wfile.flush()
            if gap_ms:
                time.sleep(gap_ms / 1000.0)
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()

    # -- routes ---------------------------------------------------------------

    def _range(self, send_body):
        spec = self.headers.get("Range")
        data = segment("waf-fp-range", SEGMENT_SIZE)
        common = [("Accept-Ranges", "bytes")]
        if not spec:
            self._static(200, "video/mp4", data, common, send_body)
            return
        unit, _, span = spec.partition("=")
        first, _, last = span.partition("-")
        if unit.strip().lower() != "bytes" or not (first or last):
            self._static(416, "text/plain", b"bad range", common, send_body)
            return
        start = int(first) if first else max(SEGMENT_SIZE - int(last), 0)
        end = min(int(last), SEGMENT_SIZE - 1) if first and last else SEGMENT_SIZE - 1
        if start > end:
            self._static(416, "text/plain", b"bad range", common + [("Content-Range", "bytes */%d" % SEGMENT_SIZE)], send_body)
            return
        self._static(206, "video/mp4", data[start:end + 1],
                     common + [("Content-Range", "bytes %d-%d/%d" % (start, end, SEGMENT_SIZE))], send_body)

    def _route(self, send_body):
        self._drain()
        url = urlsplit(self.path)
        query = parse_qs(url.query)
        number = lambda key, default: int((query.get(key) or [default])[0])
        path = url.path
        html = "text/html; charset=utf-8"
        if path == "/waf-fp/resp/java-tutorial":
            self._static(200, html, JAVA_TUTORIAL, send_body=send_body)
        elif path == "/waf-fp/resp/java-stack-trace-doc":
            self._static(200, html, JAVA_STACK_TRACE_DOC, send_body=send_body)
        elif path == "/waf-fp/resp/error-article":
            self._static(200, html, ERROR_ARTICLE, send_body=send_body)
        elif path == "/waf-fp/resp/directory-listing":
            self._static(200, html, DIRECTORY_LISTING, send_body=send_body)
        elif path == "/waf-fp/resp/php-status":
            self._static(200, html, PHP_STATUS, send_body=send_body)
        elif path == "/waf-fp/resp/php-tutorial":
            self._static(200, html, PHP_TUTORIAL, send_body=send_body)
        elif path == "/waf-fp/resp/iis-doc":
            self._static(200, html, IIS_DOC, send_body=send_body)
        elif path == "/waf-fp/resp/aspnet-error":
            self._static(200, html, ASPNET_ERROR, send_body=send_body)
        elif path == "/waf-fp/resp/webshell-training":
            self._static(200, html, WEBSHELL_TRAINING, send_body=send_body)
        elif path == "/waf-fp/resp/ruby-tutorial":
            self._static(200, html, RUBY_TUTORIAL, send_body=send_body)
        elif path == "/waf-fp/resp/log-viewer":
            self._static(200, "text/plain; charset=utf-8", LOG_VIEWER, send_body=send_body)
        elif path == "/waf-fp/resp/json-echo":
            self._static(200, "application/json", JSON_ECHO, send_body=send_body)
        elif path == "/waf-fp/resp/legacy-headers":
            self._static(200, html, "<!doctype html>\n<html><body><p>OK</p></body></html>\n",
                         [("X-Powered-By", "PHP/5.6.40"), ("X-AspNet-Version", "4.0.30319"),
                          ("X-AspNetMvc-Version", "5.2")], send_body)
        elif path == "/waf-fp/resp/plain":
            self._static(200, html, "<!doctype html>\n<html><body><p>OK</p></body></html>\n", send_body=send_body)
        elif path == "/waf-fp/stream/events":
            self._stream("text/event-stream", [json_event(i + 1, NOTES[i % 10]).encode() for i in range(12)],
                         number("gap_ms", 20), [("Cache-Control", "no-cache")], send_body)
        elif path == "/waf-fp/stream/chunked-html":
            self._stream(html, pieces_of(html_article(), 4096), number("gap_ms", 1), send_body=send_body)
        elif path in ("/waf-fp/stream/video-segment", "/waf-fp/stream/php-tag/video-segment"):
            self._stream("video/mp4", video_segment_pieces(php_tag="/php-tag/" in path),
                         number("gap_ms", 0), send_body=send_body)
        elif path in ("/waf-fp/stream/progressive-download", "/waf-fp/stream/php-tag/progressive-download"):
            self._stream("video/mp4", progressive_download_pieces(php_tag="/php-tag/" in path),
                         number("gap_ms", 2), send_body=send_body)
        elif path == "/waf-fp/stream/long-poll":
            time.sleep(number("wait_ms", 2500) / 1000.0)
            self._static(200, "application/json", '{"events":[]}', send_body=send_body)
        elif path == "/waf-fp/stream/range":
            self._range(send_body)
        else:
            # The request-side files only need "200, empty body".
            self._static(200, "text/plain", b"", send_body=send_body)

    def do_GET(self):
        self._route(True)

    do_POST = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = do_GET

    def do_HEAD(self):
        self._route(False)


def serve(port=0, host="127.0.0.1"):
    """Start the origin in a background thread. Returns (server, port)."""
    server = ThreadingHTTPServer((host, port), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, server.server_address[1]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=8000)
    ap.add_argument("--host", default="127.0.0.1")
    args = ap.parse_args()
    server, port = serve(args.port, args.host)
    print(f"waf-fp origin listening on http://{args.host}:{port}", flush=True)
    try:
        threading.Event().wait()
    except KeyboardInterrupt:
        server.shutdown()


if __name__ == "__main__":
    main()
