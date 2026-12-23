# Bench Custom Checks: File Uploads + Cookie/CSRF Chains

## WAF reference comparisons

For the WAF false-positive pack, `mockforge bench --crs VERSION` compares each
custom check outcome with the selected CRS column. Accepted versions come from
the reference JSON. `--crs-reference FILE` overrides the default
`tools/crs-reference.json` beside the checks directory. `--baseline FILE`
compares outcomes with an earlier JSON bench report and prints changed cases.
Both comparisons are included in the generated report.


`mockforge bench --conformance --conformance-custom <yaml>` runs
a YAML-defined sequence of HTTP probes against a target. Round 38 of issue
[#79](https://github.com/SaaSy-Solutions/mockforge/issues/79) extends the
YAML with three pieces that map directly to common load-test scenarios:

1. **File uploads** as multipart/form-data (single or multi-file).
2. **Cookie + CSRF capture and reuse** across subsequent requests, with
   support for parallel and sequential repetition.
3. **Whole-chain iteration** so a login + work + logout sequence can be
   exercised N times under load.

This page is the reference for the YAML knobs. The bench tool ships
single-shot custom checks since v0.3.55; the chain features below are
purely additive (existing YAML files keep working).

## File uploads (multipart/form-data)

The simplest case: send a `.json` payload as a multipart form field.

```yaml
custom_checks:
  - name: "custom:upload-json"
    method: POST
    path: /api/uploads
    expected_status: 201
    upload:
      path: /path/to/payload.json
      content_type: application/json
      field_name: file
```

The bench reads `path` off disk at request time, builds a
`multipart/form-data` body, and sets the part's `Content-Type` to the value
you supplied. `field_name` is the form key the receiving server sees;
`filename` defaults to the basename of `path` but can be overridden.

### Multi-file uploads

`uploads:` (plural) takes a list. Each file becomes its own part in the
same multipart request.

```yaml
custom_checks:
  - name: "custom:upload-evidence-bundle"
    method: POST
    path: /api/cases/{caseId}/evidence
    expected_status: 201
    uploads:
      - path: /var/cases/photo.jpg
        content_type: image/jpeg
        field_name: photo
      - path: /var/cases/report.docx
        content_type: application/vnd.openxmlformats-officedocument.wordprocessingml.document
        field_name: report
      - path: /var/cases/manifest.xml
        content_type: application/xml
        field_name: manifest
      - path: /var/cases/binary.exe
        content_type: application/octet-stream
        field_name: artifact
```

Notes:

- `body:` wins over `upload` / `uploads` when
  both are set. The bench warns on stderr so the mistake is visible.
- A file that cannot be read stops the run before anything is sent, with
  an error naming the check and the path. (Up to 0.3.249 the native executor
  printed a warning and sent the request with no body, which still passed
  against a target that answers 200 to anything.)
- For very large uploads (hundreds of MiB), `--export-requests` will write
  a brief summary like `<2 file(s): photo.jpg (image/jpeg, 1234 bytes),
  report.docx (..., 56 bytes)>` instead of dumping bytes into the JSON
  capture.

## Request bodies, headers and request targets

These fields control exactly what goes on the wire. They matter most when
the point of a check is the bytes themselves (WAF and parser testing,
[#79](https://github.com/SaaSy-Solutions/mockforge/issues/79)).

### Inline `body`

`body` is sent as written, with the check's `Content-Type` (`application/json`
when the check names none). It is not parsed, re-serialized or reordered: an
XML, form, YAML or GraphQL body goes out verbatim, and so does JSON, with its
whitespace and key order. This holds on every method, including GET, DELETE,
HEAD and OPTIONS, on both executors.

```yaml
custom_checks:
  - name: "custom:xml-delete"
    method: DELETE
    path: /api/items/1
    expected_status: 200
    headers:
      Content-Type: application/xml
    body: '<note id="1"><![CDATA[<script>x</script>]]></note>'
```

Chain substitution (`${var:NAME}` and friends) is a plain text replacement
in `body`; a captured value that contains `"` or `\` is not JSON-escaped.

### `body_file`: exact bytes from disk

`body_file` sends the file's bytes unchanged: CRLF line endings, bytes that
are not UTF-8, very large bodies. A relative path is resolved against the
directory of the YAML file, not the working directory. It is mutually
exclusive with `body`, and the `Content-Type` defaults to
`application/octet-stream` when the check sets none.

```yaml
  - name: "custom:multipart-under-custom-type"
    method: POST
    path: /api/ingest
    expected_status: 200
    headers:
      Content-Type: 'foo/test.abc.xyz; boundary=fp-boundary-79'
    body_file: bodies/raw-multipart-body.txt   # CRLF line endings, sent as is
```

A missing file fails at load time, before any request. `body_file` is only
available in a custom-checks file, not in an inline config (for example the
cloud runner's `custom_checks_yaml`). Chain substitution does not touch it.

### `chunked`: the body in pieces

`chunked` sends the check's body with `Transfer-Encoding: chunked` instead of
a `Content-Length`, in pieces you choose. Streaming and mobile clients, and
some proxies, send bodies that way, and a WAF has to put the pieces back
together before it can judge the content
([#79](https://github.com/SaaSy-Solutions/mockforge/issues/79)).

```yaml
  - name: "custom:note-in-small-chunks"
    method: POST
    path: /api/notes
    expected_status: 200
    headers:
      Content-Type: application/json
    body: '{"note":"select a type, then alert the team"}'
    chunked:
      size: 7                # bytes per chunk (default 1024; minimum 1)
      delay_ms: 0            # pause between chunks
      extension: note=1      # one chunk extension, written after every chunk size
      trailers:              # fields sent after the last chunk; announced in `Trailer`
        - ['X-Content-SHA256', '9f86d081884c7d659a2feaa0c55ad015']
```

`body` or `body_file` is sent byte for byte; only the framing is added. A
small `size` splits every word of the body across chunk boundaries, which is
the point of the test. `trailers` takes the same two shapes as `headers`.

The framing is written by the bench's own HTTP/1.1 client, the one that sends
header lists and `raw_path`, so the chunks go out exactly as written, with
`delay_ms` between them. It works with `body_file` on any method.

The following stop the run at load time, with an error naming the check:

- `chunked` without a `body` or `body_file`, or together with
  `upload`/`uploads` (send the multipart bytes with `body_file` instead);
- `size` below 1;
- a `Content-Length` header on the check: a request with both
  `Content-Length` and `Transfer-Encoding` is a request-smuggling shape, not a
  false-positive test;
- a `Transfer-Encoding` header that says anything but `chunked`;
- an `extension` with a `;`, CR, LF or NUL in it, or a trailer whose name or
  value would add a header line, or whose name is `Content-Length`,
  `Transfer-Encoding`, `Trailer` or `Host` (RFC 9110 forbids those in a
  trailer);
- pauses that could not finish in time: `delay_ms` adding up to more than
  20 seconds, where that client gives up on a request after 30.

`--use-k6` refuses every `chunked` check at load time: k6 decides the framing
of a request body itself, so it cannot send these pieces as written. The
native executor follows the same rule as for `raw_path`: it does not follow
redirects and opens one connection per request.

### Ordered and repeated `headers`

`headers` is either the original `name: value` map or an ordered list of
`[name, value]` pairs:

```yaml
    headers:
      - ['Content-Type', 'application/json']
      - ['X-Probe', 'one']
      - ['content-type', 'application/xml']   # a second Content-Type line
      - ['x-probe', 'two']
```

The list is sent in the order written, with repeats preserved and names in the
case written. A map has no order of its own; it is sent in name-sorted order.
A value written as a plain number or boolean (`Content-Length: 3`,
`X-Flag: true`) is sent as text. Quote a value that must keep its exact
spelling (`'1.10'`), and write an empty one as `''`: YAML reads a bare `null`
as no value, which is refused with an error.

A check with a header list, a `raw_path` or a `chunked` body is sent by the
bench's own HTTP/1.1 client rather than reqwest, because reqwest lowercases
names and groups repeats. That client sends exactly the headers you list,
plus `Host` and `Content-Length` when you do not list them (no `Accept`, no
`User-Agent`). It does not follow redirects, does not use proxy settings,
and opens one connection per request. It honours `--insecure`, including for
servers with an X.509 v1 self-signed certificate. It
cannot send `upload`/`uploads` (use `body_file` with a multipart body and a
`Content-Type: multipart/form-data; boundary=...` header instead), and the
bench refuses the combination at load time.

### `raw_path`: raw bytes in the request target

YAML is UTF-8, so a plain `path` cannot hold a lone byte such as 0xE9.
`raw_path` is the request target (path and query), sent byte for byte with no
percent-encoding or normalization. Inside it, `\xHH` is one byte and `\\` is a
backslash. Use single-quoted YAML so the backslashes reach the bench:

```yaml
  - name: "custom:raw-latin1"
    method: GET
    path: /encoding                  # label for reports and --conformance-custom-filter
    raw_path: '/encoding?city=Montr\xE9al&sep=\xC0\xAF&q={"a":1}'
    expected_status: 200
```

Space and control bytes are refused (they would end the request line).
Chain tokens (`${var:NAME}`) are found in the text as written, before escapes
are decoded, so `\x24{var:t}` is the literal text `${var:t}`. A captured value
is inserted as literal bytes and never read again as an escape or a token; the
finished target is checked again for space and control bytes.
Percent-encoded input (`%C0%AF`, `%E9`) needs no `raw_path`; a plain `path`
passes it through unchanged. A plain `path` is parsed as a URL, so a literal
space in it is sent as `%20` and a `"` as `%22`; use `raw_path` to send a raw
`"`.

In `--export-requests` output (`conformance-requests.json`) a `raw_path` check's
`url` is the target that was sent, with any byte that is not printable ASCII
written as `\xHH` and a backslash as `\\`, as in the YAML. A header sent more
than once (a header list) shows as an array of its values in send order.

### Per-executor behaviour

| Feature | native (default) | `--use-k6` |
|---|---|---|
| `body` on POST, PUT, PATCH | as written | as written |
| `body` on GET, DELETE, HEAD, OPTIONS | as written | as written (`http.request`) |
| `body_file` | exact bytes | exact bytes (`open(..., 'b')`) |
| `headers` as a list, in order | yes | sent, but k6 chooses the wire order |
| repeated header names | repeated lines | refused at load time: k6 joins repeats into one comma-separated header |
| `raw_path` with non-ASCII bytes | sent raw | refused at load time: k6 URLs are UTF-8 strings |
| `raw_path`, printable ASCII | sent raw | query part as written; in the path part only unreserved characters, `%XX` and `!$&'()*+,;=:@[]/` (any other byte is refused at load time, because Go would re-encode it) |
| literal space or `"` in `path` | `%20` and `%22` | `%20` and `%22` (same) |
| a pipe character in the path part of `path` | sent raw | refused at load time (Go would send `%7C`); write `%7C` |
| `upload`/`uploads` with `method: PUT` etc. | honoured | honoured |
| `chunked` body | framed as written | refused at load time: k6 decides the framing itself |
| redirects | followed (map headers); not followed (header list, `raw_path` or `chunked`) | followed (k6 default) |

The k6 executor writes JavaScript, so the file is checked first: a check it
cannot send exactly as written stops the run with an error naming the check,
instead of sending something different.

### What the response must contain

Besides `expected_status`, a check can name response headers and JSON fields
it expects. The check passes only when all of them hold, on either executor.

```yaml
  - name: "custom:upload-accepted"
    method: POST
    path: /api/uploads
    expected_status: 201
    expected_headers:
      Content-Type: 'application/json'      # a regular expression, tested against the header
      X-Request-Id: '[0-9a-f-]{36}'
    expected_body_fields:
      - name: id                            # a path into the JSON body
        type: integer
      - name: owner.name                    # a key of a key
        type: string
      - name: items[].sku                   # the first element of an array
        type: string
```

`expected_headers` maps a header name to a regular expression. The name is
looked up without regard to case; the pattern is searched for in the value, so
`json` matches `application/json; charset=utf-8`. A header that is missing
counts as an empty value. `expected_body_fields` takes `name` and `type`: the
path is keys joined by dots, and `items[]` means the first element of `items`;
the type is one of `string`, `integer`, `number`, `boolean`, `array` or
`object`. A path that is not in the body fails the check. (Up to 0.3.253 the
native executor looked a dotted path up as one literal key, so a check with one
failed there and passed under `--use-k6`.)

A WAF or proxy that rewrites a response shows up here with the status intact:
that is what the pack's response and streaming files test with
`Content-Type`.

## Cookie + CSRF capture and reuse

The bench supports a chain context: capture values from one response,
substitute them into the next request. Three substitution token shapes:

| Token | Source | Set by `extract:` |
|---|---|---|
| `${var:NAME}` | a variable | `headers:` or `body_fields:` |
| `${cookie:NAME}` | a `Set-Cookie` value | `cookies:` |
| `${header:NAME}` | alias for `${var:NAME}` | `headers:` (reads better when the source was a header) |

Unknown tokens are preserved verbatim (e.g. `${var:nope}` stays in the
request), so a missing capture is visible in the request log rather than
silently sending an empty string.

### Srikanth's Sequence 1: login + 16 parallel writes

```yaml
chain_iterations: 1

custom_checks:
  - name: "custom:login"
    method: POST
    path: /api/login
    expected_status: 200
    body: '{"user":"alice","password":"hunter2"}'
    extract:
      cookies:
        - session
      headers:
        csrf: X-CSRF-Token
      body_fields:
        user_id: data.id

  - name: "custom:do-work"
    method: POST
    path: /api/items
    expected_status: 201
    headers:
      Cookie: "session=${cookie:session}"
      X-CSRF-Token: "${var:csrf}"
    body: '{"action":"create","owner_id":"${var:user_id}"}'
    repeat:
      count: 16
      mode: parallel
```

The login request captures `session` (cookie), `csrf` (header), and
`user_id` (JSON body field at `data.id`). The follow-up `custom:do-work`
fires 16 concurrent requests, all carrying the same captured values.

### Srikanth's Sequence 2: login + sequential writes

Same shape, but `mode: sequential` (the default) fires the repeats one
after another:

```yaml
custom_checks:
  - name: "custom:login"
    method: POST
    path: /api/login
    expected_status: 200
    body: '{"user":"alice","password":"hunter2"}'
    extract:
      cookies: [session]
      headers:
        csrf: X-CSRF-Token

  - name: "custom:do-work"
    method: POST
    path: /api/items
    expected_status: 201
    headers:
      Cookie: "session=${cookie:session}"
      X-CSRF-Token: "${var:csrf}"
    body: '{"action":"create"}'
    repeat:
      count: 8
      mode: sequential
```

### Repeat both scenarios N times

`chain_iterations: N` runs the whole `custom_checks` list N times. Each
iteration starts with a **fresh** chain context, so a stale session from
iteration K can't accidentally leak into K+1.

```yaml
chain_iterations: 50

custom_checks:
  - name: "custom:login"
    ...
  - name: "custom:do-work-parallel"
    ...
    repeat:
      count: 16
      mode: parallel
  - name: "custom:do-work-sequential"
    ...
    repeat:
      count: 8
      mode: sequential
  - name: "custom:logout"
    method: POST
    path: /api/logout
    expected_status: 204
    headers:
      Cookie: "session=${cookie:session}"
```

That YAML defines the exact loop Srikanth asked for in round 38: log in,
do 16 parallel writes, do 8 sequential writes, log out, repeat 50 times.

### Substitution: where it applies

- `path:` template (e.g. `/users/${var:user_id}`).
- Every header value.
- Inline `body` text (a plain text replacement; see "Request bodies"
  above). Bodies built by the built-in reference checks are JSON-walked.
- Multipart bodies are NOT substituted (binary uploads should stay
  byte-identical across iterations).

### Extraction sources

- **Cookies**: `extract.cookies` is a list of cookie names. The bench
  walks the response's `Set-Cookie` header (multi-cookie headers are
  comma-split) and captures the matching `name=value` pair. Attributes
  after the value (`; Path=/; HttpOnly`) are dropped.
- **Headers**: `extract.headers` is a map of `var_name -> header_name`.
  Header name lookup is case-insensitive on read.
- **Body fields**: `extract.body_fields` is a map of
  `var_name -> dotted_path`. The path is a simple object walk
  (`data.token` traverses `{"data":{"token":"..."}}`); arrays and filter
  expressions are NOT supported here (use the CRUD-flow extractor for
  that). Non-string JSON values are stringified (`42` becomes `"42"`).

### Race semantics

Under `mode: parallel` with `count: N`, the chain context's **extract**
runs against the **first** response (by input order, not completion
order). Captures from the remaining N-1 racing requests are dropped.
This keeps subsequent checks deterministic. If you genuinely want to
forward a per-repeat value, run them `sequential`.

## Running

```bash
mockforge bench \
  --conformance \
  --conformance-custom scenarios/login-and-do-work.yaml \
  --target https://api.example.com/ \
  --output bench-results/
```

`--export-requests` dumps every request/response (substituted) to
`conformance-requests.json` so you can grep for what actually went on the
wire. Without it, the bench still produces the standard
`conformance-self-test.json` aggregate.

### Running some of the checks

`--conformance-custom-filter REGEX` keeps only the checks whose `name` or
`path` matches the regular expression. It works with both executors and with
the load options. Anchor it to run exactly one check:

```bash
mockforge bench --conformance --use-k6 \
  --conformance-custom checks/02-urlencoded-embedded.k6.yaml \
  --conformance-custom-filter '^custom:form-256-pairs$' \
  --target https://api.example.com/
```

Without anchors it is a substring match (`form-256` also keeps the check), and
`|` runs several (`'form-256-pairs|form-all-six'`). A filter that matches no
check stops the run with an error that lists the check names in the file.

## Load mode: `--vus`, `--rps` and `-d` (#1788)

By default a `--conformance` run is one pass over the check list (#980). A
custom-check file that has 8 checks sends 8 requests, however many `--vus`,
`--rps` or `-d` you pass to a spec-driven or built-in conformance run (those
flags are still ignored there, and the run says so).

A **custom-check-only** run (`--conformance-custom` without `--spec`) is
different: if you pass `--vus`, `--rps` or `-d` explicitly, it becomes a load
run on both executors. Flags left at their clap defaults (10 VUs, 1m) never
switch a run into load mode.

```bash
# 4 concurrent workers replay the list for 3 seconds
mockforge bench --conformance --conformance-custom checks.yaml \
  --target https://api.example.com --vus 4 -d 3s

# at most 20 requests per second, for 3 seconds (60 requests)
mockforge bench --conformance --conformance-custom checks.yaml \
  --target https://api.example.com --rps 20 -d 3s

# same, through k6
mockforge bench --conformance --conformance-custom checks.yaml --use-k6 \
  --target https://api.example.com --rps 20 -d 3s
```

| Flag | Native | `--use-k6` |
|------|--------|------------|
| `--vus N` | N workers, each looping over the whole list | `vus: N` with `duration` |
| `-d 30s` | run length (default `1m` if only `--vus`/`--rps` is given) | same |
| `--rps R` | cap on request starts per second across all workers | `constant-arrival-rate`; `--vus` is the VU pool. One iteration sends one pass of requests, so the rate is `R` requests per second, not iterations |
| `--iterations-per-sec N` (`--ips`) | N passes per second: the request cap is N × requests per pass | `constant-arrival-rate` with `rate: N`, `timeUnit: '1s'` (#1986) |
| `--max-concurrency` | not used: it is the number of targets run in parallel with `--targets-file`. The per-target concurrency is `--vus` | same |

Limits: `--vus` 1 to 1000 and `-d` 1s to 24h; anything else is an error.
`--rps` and `--iterations-per-sec` are mutually exclusive, and either one
switches the run to load mode like `--vus` and `-d` do. With
`--rps` (or `--iterations-per-sec`, through its request rate) and no `--vus`,
the pool is sized from the rate (one worker per request
per second, between 10 and 200) so the clap default of 10 does not cap the rate;
the run prints this, and warns when the achieved rate is under 90% of the cap.
Checks that need exact wire bytes (header lists, `raw_path`) go out on the raw
wire client, which opens a new connection for every request. Under load that
also measures connection setup, and the run warns when such checks are present.
Ctrl-C stops a native load run cleanly: in-flight requests finish, and the
partial report and export are written with `load.interrupted: true`.

With `--rps`, if `--vus` is too small to reach the rate (each worker waits for
its response) the achieved rate is lower; `load.achieved_rps` in the report
shows it. The last pass may be cut off when the duration ends. With
`--targets-file`, each target runs its own load run in turn.

How it composes with the YAML options:

- `chain_iterations: N` and `repeat` happen inside one pass. A load run
  repeats the whole pass, so `chain_iterations: 3` with 4 checks sends 12
  requests per pass. Each pass starts with a fresh chain context (captured
  cookies and variables do not leak between passes or workers).
- `--rps` counts every request, including each member of a
  `repeat: {mode: parallel}` burst. `--vus` does not bound a parallel burst:
  a worker that reaches a check with `repeat: {count: 16, mode: parallel}`
  sends 16 requests at once, so the requests in flight can reach
  `--vus` times the largest parallel `count`. `load.peak_in_flight` in the
  report shows what was reached.
- Without `--vus`, `--rps` and `-d`, `chain_iterations` and `repeat` work as
  before.

Reporting under load:

- `conformance-report.json` keeps the usual `checks` (passes and fails per check
  name) and gains a `load` section. Native fills it per check: request count,
  passes, fails, status distribution (`error` is a request with no response)
  and latency (min, mean, p50, p95, p99, max in ms), plus `achieved_rps` and
  `peak_in_flight`. Under k6 the per-check pass and fail counts are in the
  report as usual and k6's own summary has the latency figures.
- `--export-requests` is capped in a load run: the first 1000 exchanges are
  kept (`--export-requests-cap N` changes it, `0` is unlimited), `load.export`
  records how many were dropped. Failure details keep the first 5 per check
  name, and wire-level network events the first 1000. Single-pass runs are not
  capped.
# WAF reference comparisons

For the WAF false-positive pack, `mockforge bench --crs VERSION` compares each
custom check outcome with the selected CRS column. Accepted versions come from
the reference JSON. `--crs-reference FILE` overrides the default
`tools/crs-reference.json` beside the checks directory. `--baseline FILE`
compares outcomes with an earlier JSON bench report and prints changed cases.
Both comparisons are included in the generated report.
