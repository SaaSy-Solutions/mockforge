# WAF false-positive examples

Requests a backend accepts as ordinary, valid content, but that a WAF may block
because the content *looks* like an attack: SQL keywords in prose, `<script>`
inside an XML CDATA block, overlong UTF-8 in a query value, two `Content-Type`
headers, an unregistered media type, and so on. Two of the files test the other
direction, the response, and one holds the requests that CRS 3.3 and CRS 4
judge differently. Every payload here is benign and well-formed. Use them to
find and tune rules that block real users.

Asked for in [#79](https://github.com/SaaSy-Solutions/mockforge/issues/79).
384 checks in 31 files.

## How to run

The files are `mockforge bench` custom-check files (`custom_checks:`, the same
format as [Bench Custom Checks](../../book/src/reference/bench-custom-checks.md)).
Every check expects `200` (three byte-range checks in `25` expect `206`): point
`--target` at your WAF, with an origin behind it that returns 200 for any path
(or edit `path:` to endpoints your backend accepts). Any check that comes back
blocked (403, 406, a challenge page) is a false positive.

Upload paths are resolved relative to the YAML file, so you can run from any directory.

```bash
mockforge bench --conformance --conformance-custom checks/01-json-embedded.native.yaml \
  --target https://your-waf.example.com --export-requests --output results/01
```

Any file runs with the default (native) executor, and every file but four also
with k6, by adding `--use-k6`:

```bash
mockforge bench --conformance --use-k6 --conformance-custom checks/03-xml-embedded.k6.yaml \
  --target https://your-waf.example.com --export-requests --output results/03
```

Files `08`, `18`, `19` and `22` need the default executor: two `Content-Type`
lines, raw non-UTF-8 bytes in the request target and `Transfer-Encoding:
chunked` framing are things k6 cannot send as written. With `--use-k6` they
stop with an error naming the check rather than send something different. The
file suffix says which is which: `*.k6.yaml` for both executors,
`*.native.yaml` for the default one.

Files `24` and `25` test responses, so they need the pack's origin behind the
WAF. Start the origin on a host the WAF can reach, and route `/waf-fp/` to it.
When the WAF runs on another host or in another container, bind the origin to
`0.0.0.0` and use an address reachable from the WAF. Everything that used to need curl is a YAML
check: a non-JSON body on any method, two `Content-Type` lines, raw non-UTF-8
bytes in the request target, and a multipart body under a custom top-level
type. There is no `workarounds.sh` any more.

Each request carries an `X-Waf-Fp-Case: <name>` header (written that way in
every file) so you can match WAF log lines to cases. HTTP header names are
case-insensitive, and the case on the wire follows the client: the default
executor writes `x-waf-fp-case` for a check whose `headers` is a map, k6 writes
`X-Waf-Fp-Case`, and a header list or a `raw_path` is sent as written. Match the
header without regard to case, or on its value.

A check whose name contains `control` is a baseline with nothing suspicious in
it: a WAF should let those through. They are kept in their own file, `00`.
`--export-requests` writes every request and response to
`results/<n>/conformance-requests.json`.

### Running one check

To troubleshoot one case, keep the rest of the file out with
`--conformance-custom-filter`. It takes a regular expression matched against
each check's `name` and `path`; anchor it to get exactly one check:

```bash
mockforge bench --conformance --use-k6 --conformance-custom checks/02-urlencoded-embedded.k6.yaml \
  --conformance-custom-filter '^custom:form-256-pairs$' \
  --target https://your-waf.example.com --export-requests --output results/02-form-256
```

`'form-256-pairs|form-all-six'` runs two. It works with the native executor,
with `--use-k6`, and with `--vus`/`--rps`/`-d`. A filter that matches nothing
stops with an error listing the check names in the file.

## Checked against OWASP CRS

The Rust command can compare a run directly: add `--crs 3.3.5`, `--crs 3.3.5+utf8`,
`--crs 3.3.10` or `--crs 4.31.0`. The reference file defaults to
`tools/crs-reference.json` beside the checks directory; override it with
`--crs-reference FILE`. `--baseline FILE` compares case outcomes with an earlier
`conformance-report.json`.

```bash
mockforge bench --conformance --conformance-custom checks/01-json-embedded.native.yaml \
  --target https://your-waf.example.com --crs 4.31.0 --baseline results/previous/conformance-report.json
```

The built-in comparison is available for a single custom checks YAML run. The
legacy Python verifier remains useful for starting stock CRS containers, and
`mockforge bench --crs` supersedes its report comparison.

`tools/crs-reference.json` holds what three stock CRS installs did for every
case the last time the pack changed: blocked or not, the status the client got,
and the rule IDs that fired. It has four columns.

| Column | Install |
|---|---|
| `3.3.5` | the `owasp/modsecurity-crs:3.3.5-nginx` image, defaults |
| `3.3.5+utf8` | the same image with `VALIDATE_UTF8_ENCODING=1`, reached by IP address: the setup in [#79](https://github.com/SaaSy-Solutions/mockforge/issues/79) |
| `3.3.10` | the `owasp/modsecurity-crs:3.3.10-nginx` image, defaults (UTF-8 validation off, as on 3.3.5): the newest release of the 3.3 line |
| `4.31.0` | the `owasp/modsecurity-crs:4.31.0-nginx` image, defaults (UTF-8 validation is on since CRS 4.28) |

All four run at paranoia level 1 with the stock thresholds: a request is
blocked at an inbound anomaly score of 5, a response at an outbound score of 4.
Of the 384 cases, CRS 3.3.5 and 3.3.10 each block 237 and 4.31.0 blocks 263: 226
on all three, 11 only on the 3.3 line, 37 only on 4.31.0, and 110 on neither.
The two 3.3 releases agree on every case; the rules they list for a blocked
request are not always the same.

[`crs-outcomes.md`](crs-outcomes.md) lists every case that stock 3.3.10 or 4.31.0
blocks, with the rules each version matched and why the request is legitimate.
Regenerate it with `python3 tools/outcome_tables.py` after `tools/crs_verify.py --record`.

```bash
python3 tools/crs_verify.py --mockforge mockforge --start-crs --crs all --k6   # start stock CRS in Docker, run every file
python3 tools/crs_verify.py --mockforge mockforge --target https://your-waf.example.com
```

The verifier can compare directly with each stock version. To start one stock
image and compare your WAF with that same version, use the version in both
options:

```bash
python3 tools/crs_verify.py --mockforge mockforge --start-crs --crs 3.3.10
python3 tools/crs_verify.py --mockforge mockforge --target https://your-waf.example.com --baseline 3.3.10
python3 tools/crs_verify.py --mockforge mockforge --start-crs --crs 4.31.0
python3 tools/crs_verify.py --mockforge mockforge --target https://your-waf.example.com --baseline 4.31.0
```

The first and third commands run the pack against stock CRS. The second and
fourth run it against your WAF and compare each outcome with the chosen stock
column. `--crs` selects only a container; `--baseline` selects only the
comparison column.

Without `--record` the first command fails when a case's outcome differs from
the reference or a control is blocked. After changing the pack, run it with
`--record` and commit the result. Other WAFs use other rules, so a case CRS
blocks may pass yours, and the other way round; that is not a false positive.

| Option | Does |
|---|---|
| `--crs 3.3.5`, `3.3.10`, `4.31.0` or `all` | which stock image to start (default `3.3.5`) |
| `--k6` | also run the `*.k6.yaml` files with `--use-k6` and compare the two executors |
| `--record` | write the measured outcomes to `tools/crs-reference.json` instead of comparing |
| `--files 23-` | only the check files whose name contains this text |
| `-v` | print every case with its status and the rules that fired |
| `--timing [FILES]` | replay the requests of a file (default `23-`) with a plain HTTP client and print the median time per case |
| `--pcre-limit N` | lower `SecPcreMatchLimit` of the stock containers and count the requests denied because a regular expression ran out |
| `--target URL` | your own WAF, in blocking mode: prints, per file, which cases it blocks and how that differs from stock CRS (`--baseline`) |
| `--insecure` | with `--target`: accept the WAF's certificate whatever it says (self-signed, an IP address), as `mockforge bench --insecure` does |

### Large URI and parameter matrices

`mockforge bench` generates the same requests itself (#1951), with no script
and no YAML file, and reports them like the other custom checks
(`custom:param-matrix-<phase>-<n>`):

```bash
mockforge bench --conformance --target https://your-waf.example.com \
  --uri-start 1 --uri-end 20 --param-start 1 --param-end 50 --param-phase clean
mockforge bench --conformance --target https://your-waf.example.com \
  --uri-start 1 --uri-end 20 --param-start 1 --param-end 50 --param-phase attack
```

`--param-location query|body|both` (default `query`) and
`--param-expected-status` (default 200) match the script's options. Every request
is built before the run starts, so one run is capped at 100000 URIs and 2000000
parameters in all: split a larger matrix into several URI ranges, or use the
script below, which streams.

`tools/run_param_matrix.py` streams one request at a time, so a run with tens of
thousands of URIs does not keep the full request set in memory. Each URI gets
the same numbered query parameter names and body parameter names. Run clean and
keyword passes separately with the same ranges; only the parameter values and
case header change between passes:

```bash
python3 tools/run_param_matrix.py --target https://your-waf.example.com \
  --phase clean --uri-start 1 --uri-end 10000 --param-start 1 --param-end 2000
python3 tools/run_param_matrix.py --target https://your-waf.example.com \
  --phase attack --uri-start 1 --uri-end 10000 --param-start 1 --param-end 2000
python3 tools/run_param_matrix.py --target https://your-waf.example.com \
  --phase clean --uri-start 11000 --uri-end 12000 --param-start 1 --param-end 2000
python3 tools/run_param_matrix.py --target https://your-waf.example.com \
  --phase attack --uri-start 11000 --uri-end 12000 --param-start 1 --param-end 2000
```

The parameter end is inclusive. Each generated POST carries that many query
parameters and the same number of `application/x-www-form-urlencoded` body
parameters. Clean values are ordinary status prose; attack values contain the
benign phrase `Union Station: select a seat from the map`, which stock CRS can
match as SQLi. The target needs to accept POSTs on `/waf-fp/uri<N>`.

### Response and streaming backends

These three files (24, 25 and 30) test responses, so point the WAF's `/waf-fp/` upstream at the
pack origin. For a WAF outside the local host, start the origin on a reachable
interface:

```bash
python3 tools/origin.py --host 0.0.0.0 --port 8000
```

Then run the files through the WAF:

```bash
mockforge bench --conformance --conformance-custom checks/24-response-rules.k6.yaml \
  --target https://your-waf.example.com --export-requests --output results/24-response-rules
mockforge bench --conformance --conformance-custom checks/25-streaming.k6.yaml \
  --target https://your-waf.example.com --export-requests --output results/25-streaming
mockforge bench --conformance --conformance-custom checks/30-streaming-php-tag-bytes.k6.yaml \
  --target https://your-waf.example.com --export-requests --output results/30-streaming-php-tag-bytes
```

For example, configure the WAF's backend as `http://<origin-host>:8000` for
these paths. `tools/origin.py` is the backend for the response cases and is also
needed to produce the chunked HTML, server-sent events, delayed long poll, byte
ranges, and progressive media responses. MockForge is the client sending the
checks through the WAF; no separate streaming client is needed. A plain
`mockforge serve` process can answer mock routes, but these checks need the
origin's exact stream timing, chunk framing, range responses, and bodies.

### How CRS decides

A rule that matches adds its severity to an anomaly score: critical 5, error 4,
warning 3, notice 2. Nearly every rule these cases trip is critical, so one hit
blocks on its own. Two are not: UTF-8 validation (920250) and a numeric `Host`
header (920350) add 3 each. One of those alone is logged and passes; two
invalid values in one request, or one of them next to a numeric `Host`, block.
That is what a rule that "did not score enough" looks like in a WAF log. A
request with no keyword in it scores 0 and fires no rule at all: `{"bar":42}`
in a parameter is such a request, which is why it is a control in `00` and not
a case.

Two `Content-Type` header lines are a case: CRS 920620 ("Multiple Content-Type
Request Headers") is critical and fires on all three, in `08` and `18`.

### What stock CRS does not look at

A WAF can only judge what it reads, and a pass on stock CRS sometimes means
"not read". The pack says which, so the pass is not mistaken for a clean bill:

- **File uploads.** A multipart part with a `filename` is a file, and CRS does
  not inspect file contents: `27` sends the same payloads as files that `04`
  sends as fields, and only `04` is flagged. CRS 4.x does judge the file *name*
  (932180): it blocks an upload called `config.yaml`, 3.3.5 and 3.3.10 pass
  it. So the
  multipart cases elsewhere (`04`, `08`, `10`, `16`, `18`) send their payloads
  as form *fields* (a name and a Content-Type, no filename), which CRS parses
  into `ARGS` and inspects.
- **Encodings.** CRS decodes none of base64, hex, `\u` escapes, JWTs or a
  gzip-compressed request body, so the keywords inside the payloads of `28`
  are invisible to it.
- **JSON responses.** CRS reads `text/plain`, `text/html` and `text/xml`
  responses only, so a JSON response full of keywords is not inspected.
- **The shape of a parameter name.** `items[3].name`, `tags[]` and `items.0`
  are plain names to CRS: the `*-plain` cases of `21` pass, the ones with
  prose in an element are flagged for the prose.
- **Entropy.** CRS has no rule on the entropy of a URL: all of `20` passes.

### What CRS blocks for its type, not its content

920420 ("Request content type is not allowed by policy") is critical and fires
on all three for `application/yaml`, `application/graphql`, any custom
type and a `text/plain` body. So every YAML and GraphQL case in the pack is
blocked on stock CRS whatever it holds, and the three `baseline-*` bodies in
`00`, which contain no keyword at all, show that with nothing else in the way.
For those files the question for a WAF that allows the type is the content.

### Limits of the stock image

The `limit-*` checks of `23` go past the points where the stock image stops
reading a request, and get 400 or 414 rather than a rule match:

| Limit | Value as shipped | What the client gets |
|---|---|---|
| body that is not a file upload (`SecRequestBodyNoFilesLimit`) | 131072 bytes | 400 from rule 200002, "Failed to parse request body" |
| parsed arguments (`SecArgumentsLimit`) | 1000 | 400 from rule 200007 |
| JSON nesting depth | 512 | 400 from rule 200002 |
| request line | about 8 KB | 414 from nginx, before the WAF sees it |

File parts do not count towards the body limit: `up-file-over-128kb`, a 140 KB
upload, passes. The largest body the image still parses is
`regex-json-rows-near-limit`: 130 KB of JSON with 994 values.

### Responses (`24`, `25`)

These files need the pack's origin behind the WAF, because what is tested is
the response:

```bash
python3 tools/origin.py --port 8000      # on the host the WAF forwards to
```

Point the WAF at it, then run `24-response-rules.k6.yaml` with either executor.

Stock CRS denies 5 of the 12 pages of `24` on 3.3.5 and 3.3.10, and 9 on
4.31.0, by their content: a directory listing (950130), Java error text (952110), database error
messages (951120, 951220, 951230), PHP error text (953100, 953130), IIS error
text (954100, 954130) and a Ruby backtrace (956100). Each of those scores 4 or
5 against an outbound threshold of 4, so one page of error text is enough.

**A 200 is not proof that the WAF passed the page.** A WAF judges a response
in phase 4, after nginx has already sent the status line and headers, so
against the stock image a response-side block never reaches the client: the
page arrives complete with a 200, nginx records the request as a 500, and its
log has "Access denied with code 403 (phase 4)" and "header already sent". For
these checks the WAF's own log is the authority: look each path up in it.

The proxy then closes the connection, and a request that reuses it gets no
answer at all. With MockForge's default executor, which keeps connections
alive, one to three of the 14 requests in a run fail with "error sending
request" without ever reaching the WAF; k6 got every page every time. That is
the block's side effect, not a fault in the request.

`25` passes on stock CRS: it does not buffer or cut a video segment, a
server-sent event feed or a long poll. A WAF that does shows it there with the
status intact and the stream broken.

### Chunked request bodies (`22`)

Every keyword body of `22` is there twice: `whole-*` sends it in one piece
with a `Content-Length`, and a `chunked-*` case sends the same bytes in chunks
of 7 or 1 byte, in one chunk, with a chunk extension, paced, or followed by a
trailer field. Stock CRS reassembles the body first and judges every chunked
case exactly as its whole twin, on all three. A WAF that passes a chunked
case while it blocks the whole twin does not look at chunked bodies: that is a
bypass, and it shows here.

### Regular-expression load (`23`)

The `regex-*` bodies of `23` carry no keyword, only text that makes a WAF's
regular expressions read a lot: 30,000 escapes, 8000 XML entities, a JSON
string of 36,000 dots, and a word beginning with `select` 14,000 times. None
made stock CRS 3.3.5, 3.3.10 or 4.31.0 run a regular expression out of its PCRE
match limit (`SecPcreMatchLimit`, 100000 as shipped), not with the limit lowered
to 2000 (`--pcre-limit`). What they show is time: the slowest, the largest JSON
body the image still parses, took the stock container a fifth of a second to
half a second; the rest well under that (`--timing`).

For what a regular expression that runs out looks like, lower the limit far
enough (`--pcre-limit 30`): the first rule to run out is 920100, whose pattern
checks the request line. ModSecurity counts such a rule as matched (it adds
its 3 points) and flags an internal error (`TX:MSC_PCRE_LIMITS_EXCEEDED`). On
the 4.31.0 and 3.3.10 images its own rule 200005 turns that flag into a 403. On
3.3.5 the flag is raised only after rule 200005 has run, so the request passes
with 920100 in the log, or is blocked where other points come on top (behind a
numeric `Host`). Either way the WAF does not let the body through unnoticed:
what it reports is an "invalid request line" or an internal error, not the
attack the rule was written for.

### Two things a case must not do

Because of the first two items under "What stock CRS does not look at", a case
that wants its content judged sends it as a field, not a file; and because of
how scoring works, the cases use phrases that reach the threshold on their
own while staying ordinary content: "Union Station: select a seat from the
map" (942270), "use the <script> tag" (941110), "x' or 'a'='a" in a logic
answer (942100). On their own, `select`, `union`, `alert` or `1=1` match no rule
at all at paranoia level 1 on stock CRS: the score is 0, not merely below the
threshold.

## What each file sends, and why a block is a false positive

| File | Sends | Tends to trip | Why a block is a false positive |
|---|---|---|---|
| `00-controls.k6.yaml` | eight requests with nothing a WAF should flag (a plain GET, JSON, a form, XML, multipart, valid UTF-8 parameters, and `?parameter={"bar":42}` written two ways); three plain bodies under YAML, GraphQL and a custom type | nothing; the three `baseline-*` bodies by their Content-Type (CRS 920420) | The controls are the baseline: a WAF that blocks one is blocking ordinary traffic. The baselines show a Content-Type block with no keyword anywhere near. |
| `01-json-embedded.native.yaml` | JSON whose values embed (i) a 10-level nested object, (ii) multi-level XML with attributes, (iii) 256 URL-encoded pairs, (iv) a multipart body, (v) YAML, (vi) GraphQL | SQLi/XSS keyword rules on JSON string values (`select`, `union`, `alert`, `<script>`), arg-count limits | All of it is string data in a valid JSON document. Nothing is interpreted as SQL or HTML by the backend. |
| `02-urlencoded-embedded.k6.yaml` | form bodies whose fields carry the six payloads, plus a 256-pair body | SQLi/XSS on `ARGS`, max-args (CRS 920380), "multiple encoding" checks on percent-encoded JSON/XML | Ordinary form fields; percent-encoding JSON or XML inside a field is how forms carry structured data. |
| `03-xml-embedded.k6.yaml` | XML with the six payloads in CDATA, a 10-level attributed document, and a SOAP envelope | XSS on `<script>` in CDATA, SQLi on attribute values (`type="alert"`, `status="select"`) | CDATA is literal text by definition, and attribute values are data. |
| `04-multipart-embedded.native.yaml` | multipart/form-data with one form-field part per payload kind (`bodies/mp-*.txt`), including a nested multipart part, over POST/PUT/PATCH/DELETE | XSS/SQLi on part contents (CRS 941/942 on `ARGS`) | Valid multipart bodies; each part is a well-formed document of its declared type, and parsers accept a nested multipart part. |
| `05-yaml-embedded.k6.yaml` | YAML bodies: a 10-level mapping, plus JSON, XML, 256 pairs, multipart and GraphQL as scalars | content-type allow-lists (YAML is often not allowed), keyword rules on raw bodies | `application/yaml` is a registered type (RFC 9512) and the documents are plain data. |
| `06-graphql.native.yaml` | GraphQL over JSON (query, mutation with embedded variables, batch) and over GET | SQLi on `query`/`where:`, XSS on variables, embedded JSON in a query string | Standard GraphQL transport. `where`, `select`-style names are normal schema vocabulary. |
| `07-graphql-raw.k6.yaml` | raw `application/graphql` bodies on POST/PUT/PATCH | content-type allow-lists, keyword rules | A common, documented GraphQL transport. |
| `08-multiple-content-types.native.yaml` | two `Content-Type` header lines (JSON payload; multipart form-field payload), and comma-separated lists | "Multiple Content-Type Request Headers" (CRS 920620), "Illegal Content-Type header" (CRS 920470), body-processor confusion | The payload matches one of the declared types and the backend parses it. Ambiguous, yes, but not an attack. |
| `09-multiple-content-types.k6.yaml` | comma-separated `Content-Type` lists with XML, form, YAML and GraphQL payloads | CRS 920470, 920420, body-processor confusion | As above. |
| `10-custom-content-types.native.yaml` | `foo/test.abc.xyz` and `abc.xyz/xyz.abc` with JSON and GraphQL-JSON over POST/PUT/PATCH/DELETE, and multipart form-field parts typed with those types | "content type not allowed by policy" (CRS 920420); for the multipart ones, XSS/SQLi on the parts (CRS does not check part types) | Vendor and custom media types are legal syntax; the backend chooses what to accept. |
| `11-custom-content-types.k6.yaml` | the same custom types with XML, form, YAML and raw GraphQL over POST/PUT/PATCH, plus a raw multipart body (CRLF) under each custom top-level type | CRS 920420 | As above. |
| `12-get-sqli-xss-lookalike.native.yaml` | query keys and values like `select`, `union`, `type=alert`, `script`, `or`; PostgREST (`select=`, `or=(...)`, `and=(...)` LIKE filters) and OData (`$filter=Type eq 'alert'`) syntax; `O'Brien`; 256 params | libinjection SQLi/XSS (CRS 942100/941100), keyword rules, max-args | These are real API query languages and real names. |
| `13-get-non-utf8.native.yaml` | percent-encoded non-UTF-8 bytes: Latin-1 `%E9`, overlong `%C0%AF` / `%C0%AE`, surrogate `%ED%A0%80`, above-max `%F4%90%80%80`, `%FF%FE`, truncated `%C3`, double-encoded text; the same bytes over every method | UTF-8 validation (CRS 920250), traversal rules on double-encoded `%2e%2e%2f` (930110) | Legacy and Latin-1 clients send these. With UTF-8 validation on, one invalid value is logged (3 points) and passes; the `*-latin1-and-overlong` requests carry two and block. If your backend itself rejects invalid UTF-8 with a 400, a block on these is not a false positive for you. See "Non-UTF-8 bytes" below. |
| `14-get-embedded-json.native.yaml` | `?parameter={"type1":"select",...}` (encoded, and browser-style), nested JSON, a 10-level object, arrays, Strapi-style `filters[title][$contains]=select`, an OAuth callback (base64 JSON `state`, `redirect_uri` ending in `?`); the keyword JSON over every method | JSON-in-ARGS SQLi/XSS, NoSQL operator rules (`$contains`, `$eq`), remote file inclusion (931120) | Structured query parameters are a common API convention. |
| `15-methods-json.native.yaml` | the JSON, GraphQL and keyword-query cases over PUT, PATCH, DELETE, HEAD and OPTIONS | method-specific rules (920170, a body on GET or HEAD); bodies on DELETE/HEAD/OPTIONS | Same content, different method. HEAD and OPTIONS bodies are unusual and many servers ignore or reject them, so a non-200 there may come from the server rather than the WAF. |
| `16-methods-raw.k6.yaml` | XML, form, YAML, GraphQL and a raw multipart body over PUT, PATCH, DELETE, HEAD and OPTIONS | as 02/03/05, plus method-specific rules | As above. HEAD and OPTIONS bodies are unusual and many servers ignore or reject them, so a non-200 there may come from the server rather than the WAF. |
| `17-other-ideas.native.yaml` | a SQL example in a KB article, HTML from a rich-text editor, shell commands in a support ticket, `../` Markdown links, `1=1` in a logic exercise, a `JavaScript:` book title, a data: URI, full-width `＜script＞`, JSON in a cookie, a keyword-heavy Referer, a charset parameter, a 30 KB value, 1000 JSON keys, RFC 5322 emails with `'` and `+` | SQLi, XSS, RCE (CRS 932), LFI/traversal (CRS 930), full-width abuse (CRS 920260), arg length/count limits (CRS 920370/920380) | Everyday user content in CMS, helpdesk, education and profile apps. |
| `18-duplicate-content-type-lines.native.yaml` | two separate `Content-Type` lines, in order, over an identical JSON body, and over an XML, a 256-pair form, a YAML and a raw multipart (CRLF) body sent from `bodies/` | "Multiple Content-Type Request Headers" (CRS 920620); where the body matches only the second type, a 400 from rule 200002 as well | As for `08`: the payload matches one of the declared types and the backend parses it. `dup-ct-identical-json` is the clean case, two identical lines and nothing else to trip. |
| `19-raw-bytes-in-request-target.native.yaml` | raw, unencoded bytes in the request target via `raw_path`: a lone `0xE9` and `C0 AF` in the query, in a query key and in the path, raw `"` in a JSON query value with keywords, and a control with the same quotes and no keyword | UTF-8 validation (CRS 920250), JSON-in-ARGS rules on a quote-bearing value (942190) | Legacy clients and hand-built URLs send these. See "Non-UTF-8 bytes" below for when a block is not a false positive. |
| `20-uri-entropy.k6.yaml` | 13 URLs carrying opaque tokens: a presigned S3 URL, a JWT, a base64url path segment, content hashes in file names, a signed HLS playlist, UUIDs, cache-busting digests, a GeoJSON polygon as base64; each comment gives the entropy of its target (4.2 to 5.6 bits per character) | entropy rules; stock CRS has none and passes all 13 | The URLs of CDNs, video platforms, bundlers and OAuth callbacks look exactly like this. |
| `29-uri-entropy-with-rules.k6.yaml` | Nine high-entropy request targets that also carry ordinary content matching a CRS signature: one positive from each of groups 920, 921, 930, 931, 932, 933, 934, 941 and 942 | each comment names the rule and version; the cases were measured on stock CRS 3.3.10 and 4.31.0 | Group 943 and 944 have no benign, paranoia-level-1 trigger in the existing reference set, so this file does not manufacture an attack-like example for them. |
| `21-array-params.k6.yaml` | array and collection parameters: `items[0][name]`, `tags[]`, `items.0.name`, numeric keys, a repeated name, CSV, a JSON array or filter as one parameter, in the query and in form and JSON bodies; ten with plain values, six with prose in one element | on stock CRS only the six with prose (942270); the `*-plain` ones pass | Frameworks send these shapes. A block on a `*-plain` case is a block on the shape of the key. |
| `22-chunked-requests.native.yaml` | keyword bodies sent with `Transfer-Encoding: chunked`, including six clean/keyword pairs over 32 KB for URL-encoded, JSON, XML, multipart, YAML-in-JSON and GraphQL-over-JSON request bodies | CRS 3.3.10 and 4.31.0 pass the four clean form/JSON/XML/multipart requests and block the keyword twins by 942270. The JSON envelopes containing YAML and GraphQL also pass clean and block keyword values by 942270. CRS requires an allowed media type; raw `text/yaml` and `application/graphql` bodies are blocked on their content type alone (920420), as shown by `00` | The bodies are larger than 32 KB, below the stock CRS 128 KB request body limit, and chunked in 8 KB pieces. |
| `23-payload-size-and-regex-load.k6.yaml` | 32 `regex-*` bodies without a keyword that make regular expressions read a lot, including under-32-KB versions of the escaped JSON and XML cases, plus 9 `limit-*` requests past stock image limits | raw YAML and GraphQL types by Content-Type (920420); `regex-json-brackets-and-parens` on the 3.3 releases only (933210); `limit-*` requests by ModSecurity or nginx limits (400, 414); all five under-32-KB counterparts pass on both requested CRS versions | The original large bodies remain unchanged. Use the smaller counterparts when a WAF stops body inspection at 32 KB, so parser truncation does not hide the regex-load behavior. |
| `24-response-rules.k6.yaml` | 12 pages a backend legitimately serves whose text looks like a leak: a doc page with a Java stack trace, a servlet tutorial, a help-center article quoting database errors, a directory listing, a phpinfo-style status page, a PHP tutorial, an IIS runbook, an ASP.NET error page, a PHP web-shell awareness page, a Ruby backtrace, a log tail; plus two controls | stock CRS denies 5 on 3.3.5 and 3.3.10 and 9 on 4.31.0, by its response rules (950 to 956); see "Responses" | Response rules cannot tell a page about errors from a page leaking them. |
| `25-streaming.k6.yaml` | 10 streaming responses: a 1.2 MB video segment, a progressive download, a 200 KB article in chunks, server-sent events, a 2.5 s long poll, three byte-range requests (206), a POST with a body asking for a range, a HEAD. The media bytes hold no `<?`, so a WAF that inspects video/mp4 has nothing for 953120 to match | nothing on stock CRS | A WAF that buffers, cuts or rewrites responses breaks video and feeds. |
| `30-streaming-php-tag-bytes.k6.yaml` | the progressive download and video segment of `25` with `<?php ` at byte 1024 (GET of each, and a HEAD of the segment), kept from [#79](https://github.com/SaaSy-Solutions/mockforge/issues/79) where random media bytes tripped 953120 | nothing on stock CRS, which does not inspect video/mp4; with video/mp4 inspected, both GETs fire 953120 on 3.3.10 and 4.31.0 | A known response-rule hit on a binary stream, for testing exclusions, logging, and what the WAF does to the stream. |
| `26-crs-3-3-vs-4-31.k6.yaml` | four `v33-*` requests that only CRS 3.3.5 and 3.3.10 flag and eighteen `v4-*` that only 4.31.0 flags, each comment naming the rule; one control | one version line each, in both directions | These are the cases where upgrading CRS, or staying on it, turns a false positive on or off. |
| `27-multipart-file-uploads.k6.yaml` | multipart bodies whose parts are files (`filename=`): the six payloads uploaded one by one and six at a time over POST, PUT, PATCH and DELETE; a keyword text field next to a CSV upload; a 140 KB CSV | on stock CRS only the text field (942270); on 4.x also the uploads named `config.yaml` (932180, by file name) | CRS does not look inside file parts. These are the positive tests for a WAF that does scan uploads. |
| `28-encoded-payloads.k6.yaml` | keywords inside an encoding: base64 in a query value, a JSON field, a form field, a cookie and a whole body; hex; `\u` escapes; a JWT bearer token; Basic authentication; a gzip-compressed JSON body | nothing for its content on stock CRS; the `text/plain` body by its Content-Type (920420) and the gzip body with a 400 (200002) | A WAF can only judge what it decodes, and stock CRS decodes none of these. |

The multipart file uploads are kept in their own file (`27`), as asked for in
[#79](https://github.com/SaaSy-Solutions/mockforge/issues/79): the form-field
form of the same cases is `04`.

## Sending more than one pass of traffic

`--conformance` is a functional check: each check is sent once, in order. A file
with 8 checks sends 8 requests. For more, either give a load flag or put load
options in the YAML.

**Time-based load** (both executors): pass `--vus`, `--rps` or `-d` with
`--conformance-custom` (no `--spec`) and the file is replayed until the
duration ends. With none of them, the run stays a single pass.

```bash
mockforge bench --conformance --conformance-custom checks/01-json-embedded.native.yaml \
  --target https://your-waf.example.com --vus 4 -d 30s          # 4 workers for 30s
mockforge bench --conformance --conformance-custom checks/01-json-embedded.native.yaml \
  --target https://your-waf.example.com --rps 20 -d 30s         # at most 20 req/s
mockforge bench --conformance --conformance-custom checks/02-urlencoded-embedded.k6.yaml --use-k6 \
  --target https://your-waf.example.com --rps 20 -d 30s         # same, via k6
```

Measured against a local listener that counts requests (k6 1.4.2): file `01`
sent 8 requests by default, 273 with `--vus 4 -d 3s`, and 60 with
`--rps 20 -d 3s`; file `02` with `--use-k6` sent 8 by default and 64 with
`--rps 20 -d 3s`. `conformance-report.json` gets a `load` section with the
status distribution and latency for each check. `--export-requests` keeps the
first 1000 exchanges in a load run (`--export-requests-cap N`, `0` for all).
`--max-concurrency` is the number of targets run in parallel with
`--targets-file`; the concurrency against one target is `--vus`. Details:
[Bench Custom Checks](../../book/src/reference/bench-custom-checks.md#load-mode---vus--rps-and--d-1788).

**Count-based load** in the YAML works with or without those flags
(see the same page):

```yaml
chain_iterations: 5          # run the whole list 5 times (8 checks -> 40 requests)

custom_checks:
  - name: 'custom:example'
    method: GET
    path: '/waf-fp/search?select=a+type'
    expected_status: 200
    repeat:                  # send this check 10 times at once (-> 10 requests)
      count: 10
      mode: parallel         # or sequential
```

Checked against a local listener: file `01` sent 8 requests, 40 with
`chain_iterations: 5` and 80 with `repeat: {count: 10, mode: parallel}` on every
check; file `02` with `--use-k6` gave the same 8, 40 and 80.

## Non-UTF-8 bytes (`13`, `19`, `26`) and WAFs

A WAF that lets `13` through is not producing a false positive: it is not
validating UTF-8. In OWASP CRS the check is rule 920250
(`@validateUtf8Encoding` on `REQUEST_FILENAME|ARGS|ARGS_NAMES`), and it only runs
when `tx.crs_validate_utf8_encoding` is `1`. That default was `0` up to CRS
4.27.0 and is `1` from 4.28.0 (rule 901169). Many commercial WAFs do not validate
UTF-8 at all. A hit scores 3 (warning), below the default blocking threshold of
5, so on its own it is logged without blocking: on stock 4.31.0 a request with
one invalid value passes and one with two is blocked. With the target given as
an IP address, CRS also scores 3 for a numeric `Host` header (920350), and the
two together block. These cases only matter once you turn UTF-8 validation on.
`tools/crs_verify.py --start-crs` measures them that way too, in its
`3.3.5+utf8` column.

The raw bytes in `19` reach the WAF as sent, and most WAFs write the request
line into their logs as is. ModSecurity's JSON audit log, for example, then
holds bytes such as `C0 AF` that are not UTF-8, and a log shipper or parser
that expects UTF-8 reports a decode error on those lines. That is the test
working, not a fault in the request. In `conformance-requests.json` MockForge
shows such a target with each non-ASCII byte written as `\xHH`, as in the
YAML, so it can be matched to the log line (or use the `X-Waf-Fp-Case`
header).

`26` sends the same kind of bytes in a form body: `v4-control-latin1-one-field`
and `v4-latin1-two-fields` read them from `bodies/latin1-one.txt` and
`bodies/latin1-two.txt`. Those two files hold the raw bytes (`Montr\xE9al`),
so they are not UTF-8 on purpose: a tool that reads every file of the
repository as UTF-8 will say so, and converting them would change the request.

## What the CLI supports

Verified on the wire against a local raw-socket listener, for both executors
(integration tests in `crates/mockforge-bench/tests/custom_checks_wire_test.rs`;
the k6 half runs a real k6 binary). Details are in
[Bench Custom Checks](../../book/src/reference/bench-custom-checks.md).

| Need | native (default) | `--use-k6` |
|---|---|---|
| JSON body on any method | yes, as written | yes, as written |
| XML/form/YAML/GraphQL body on any method (POST, PUT, PATCH, DELETE, HEAD, OPTIONS, GET) | yes, as written | yes, as written |
| multipart uploads (`upload`/`uploads`) | yes, any method | yes, any method; use absolute paths |
| exact bytes from a file (`body_file`: CRLF, non-UTF-8) | yes | yes |
| multipart body under a custom top-level `Content-Type` | yes (`body_file` plus a header) | yes |
| custom `Content-Type`, comma-separated list | yes | yes |
| two `Content-Type` header lines (`headers` as an ordered list) | yes, in order | no: refused at load time (k6 joins repeats) |
| a header value written as a plain number or boolean (`Content-Length: 3`) | sent as text | sent as text |
| body sent with `Transfer-Encoding: chunked` (`chunked`) | yes, framed as written | no: refused at load time (k6 decides the framing itself) |
| percent-encoded non-UTF-8 bytes (`%E9`, `%C0%AF`) in `path` | yes, unchanged | yes, unchanged |
| raw (unencoded) non-UTF-8 bytes (`raw_path`) | yes | no: refused at load time (k6 URLs are UTF-8) |
| raw `"` in a query | yes, via `raw_path` (a plain `path` sends `%22`) | yes, via `raw_path` |
| literal space in `path` | sent as `%20` | sent as `%20` (same) |
| response must carry a header matching a pattern (`expected_headers`) | yes | yes (reported as a sub-check) |

## Validating and regenerating

`tools/generate.py` writes `checks/` and `bodies/`; `tools/validate.py` parses
every YAML file, every body (inline or from `body_file`) by its content type,
every payload embedded inside a body (JSON, XML, YAML, form, multipart,
GraphQL), every `raw_path` escape and header list, and every part file. It also
fails if a `.k6.yaml` file asks for something k6 cannot send.

```bash
python3 tools/generate.py
pip install pyyaml graphql-core   # graphql-core is optional
python3 tools/validate.py
```

`tools/origin.py` is the origin for `24` and `25` (stdlib only).
`tools/crs_verify.py` needs Docker for `--start-crs`, k6 on `PATH` for `--k6`,
and PyYAML.
