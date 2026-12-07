# WAF false-positive examples

Requests a backend accepts as ordinary, valid content, but that a WAF may block
because the content *looks* like an attack: SQL keywords in prose, `<script>`
inside an XML CDATA block, overlong UTF-8 in a query value, two `Content-Type`
headers, an unregistered media type, and so on. Every payload here is benign
and well-formed. Use them to find and tune rules that block real users.

Asked for in [#79](https://github.com/SaaSy-Solutions/mockforge/issues/79).

## How to run

The files are `mockforge bench` custom-check files (`custom_checks:`, the same
format as [Bench Custom Checks](../../book/src/reference/bench-custom-checks.md)).
Every check expects `200`: point `--target` at your WAF, with an origin behind
it that returns 200 for any path (or edit `path:` to endpoints your backend
accepts). Any check that comes back blocked (403, 406, a challenge page) is a
false positive.

Upload paths are resolved relative to the YAML file, so you can run from any directory.

Both executors send every body as written, so any file runs with either one.
The default (native) executor:

```bash
mockforge bench --conformance --conformance-custom checks/01-json-embedded.native.yaml \
  --target https://your-waf.example.com --export-requests --output results/01
```

The k6 executor, by adding `--use-k6`:

```bash
mockforge bench --conformance --use-k6 --conformance-custom checks/03-xml-embedded.k6.yaml \
  --target https://your-waf.example.com --export-requests --output results/03
```

The file suffix says what a file needs. `*.native.yaml` files use something the
k6 path cannot do (uploads, repeated header lines, raw non-UTF-8 bytes, or
just an older layout); `*.k6.yaml` files are plain bodies that both executors
send. Files `18` and `19` are native only, and `--use-k6` stops with an error
naming the check rather than send something different.

Everything that used to need curl is now a YAML check: a non-JSON body on any
method, two `Content-Type` lines, raw non-UTF-8 bytes in the request target,
and a multipart body under a custom top-level type. There is no `workarounds.sh`
any more.

Each request carries an `X-WAF-FP-Case: <name>` header so you can match WAF log
lines to cases. Checks whose name contains `control` are baselines with nothing
suspicious in them: a WAF should let those through. `--export-requests` writes every request and response to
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

Every case except the controls is blocked by a stock OWASP CRS 3.3.5 WAF
(ModSecurity v3 + nginx, the `owasp/modsecurity-crs:3.3.5-nginx` image) at
paranoia level 1 with the default blocking threshold of 5, with PUT, PATCH and
DELETE allowed. Each case trips a rule through its content (CRS 941 XSS, 942
SQLi, 930 traversal, 931 remote file inclusion), through its Content-Type (CRS
920420, 920470), or, for the invalid UTF-8 cases in `13` and `19`, through UTF-8
validation (see "Non-UTF-8 bytes" below). `tools/crs_verify.py` re-runs that
check: it starts the WAF in Docker, runs every file, and fails if a case gets
through or a control is blocked.

```bash
python3 tools/crs_verify.py --mockforge mockforge --start-crs          # add --k6 for the k6 executor
python3 tools/crs_verify.py --mockforge mockforge --target https://your-waf.example.com
```

Two things that make a case pass a CRS WAF without being looked at, which is
why the pack avoids them:

- **File uploads.** A multipart part with a `filename` is a file, and CRS does
  not inspect file contents. The multipart cases (`04`, `08`, `10`, `16`, `18`)
  send their payloads as form *fields* (a name and a Content-Type, no filename),
  which CRS parses into `ARGS` and inspects.
- **Keywords alone.** `select`, `union` or `alert` on their own, or `1=1` in a
  sentence, do not reach the threshold. The cases use phrases that do, while
  staying ordinary content: "Union Station: select a seat from the map"
  (942270), "use the <script> tag" (941110), "x' or 'a'='a" in a logic answer
  (942100).

Other WAFs use other rules, so a case CRS blocks may pass yours. That pass is
not a false positive.

## What each file sends, and why a block is a false positive

| File | Sends | Tends to trip | Why a block is a false positive |
|---|---|---|---|
| `01-json-embedded.native.yaml` | JSON whose values embed (i) a 10-level nested object, (ii) multi-level XML with attributes, (iii) 256 URL-encoded pairs, (iv) a multipart body, (v) YAML, (vi) GraphQL | SQLi/XSS keyword rules on JSON string values (`select`, `union`, `alert`, `<script>`), arg-count limits | All of it is string data in a valid JSON document. Nothing is interpreted as SQL or HTML by the backend. |
| `02-urlencoded-embedded.k6.yaml` | form bodies whose fields carry the six payloads, plus a 256-pair body | SQLi/XSS on `ARGS`, max-args (CRS 920380), "multiple encoding" checks on percent-encoded JSON/XML | Ordinary form fields; percent-encoding JSON or XML inside a field is how forms carry structured data. |
| `03-xml-embedded.k6.yaml` | XML with the six payloads in CDATA, a 10-level attributed document, and a SOAP envelope | XSS on `<script>` in CDATA, SQLi on attribute values (`type="alert"`, `status="select"`) | CDATA is literal text by definition, and attribute values are data. |
| `04-multipart-embedded.native.yaml` | multipart/form-data with one form-field part per payload kind (`bodies/mp-*.txt`), including a nested multipart part, over POST/PUT/PATCH/DELETE | XSS/SQLi on part contents (CRS 941/942 on `ARGS`) | Valid multipart bodies; each part is a well-formed document of its declared type, and parsers accept a nested multipart part. |
| `05-yaml-embedded.k6.yaml` | YAML bodies: a 10-level mapping, plus JSON, XML, 256 pairs, multipart and GraphQL as scalars | content-type allow-lists (YAML is often not allowed), keyword rules on raw bodies | `application/yaml` is a registered type (RFC 9512) and the documents are plain data. |
| `06-graphql.native.yaml` | GraphQL over JSON (query, mutation with embedded variables, batch) and over GET | SQLi on `query`/`where:`, XSS on variables, embedded JSON in a query string | Standard GraphQL transport. `where`, `select`-style names are normal schema vocabulary. |
| `07-graphql-raw.k6.yaml` | raw `application/graphql` bodies on POST/PUT/PATCH | content-type allow-lists, keyword rules | A common, documented GraphQL transport. |
| `08-multiple-content-types.native.yaml` | two `Content-Type` header lines (JSON payload; multipart form-field payload), and comma-separated lists | "Illegal Content-Type header" (CRS 920470), body-processor confusion | The payload matches one of the declared types and the backend parses it. Ambiguous, yes, but not an attack. |
| `09-multiple-content-types.k6.yaml` | comma-separated `Content-Type` lists with XML, form, YAML and GraphQL payloads | CRS 920470, content-type allow-lists | As above. |
| `18-duplicate-content-type-lines.native.yaml` | two separate `Content-Type` lines, in order, over an XML, 256-pair form, YAML and raw multipart (CRLF) body sent from `bodies/` | "Illegal Content-Type header" (CRS 920470), body-processor confusion on a non-JSON body | As for `08`: the payload matches one of the declared types and the backend parses it. |
| `19-raw-bytes-in-request-target.native.yaml` | raw, unencoded bytes in the request target via `raw_path`: a lone `0xE9` and `C0 AF` in the query, in a query key and in the path, plus raw `"` in a JSON query value (keyword values, and a plain `{"bar":42}` control) | UTF-8 validation (CRS 920250), multiple-encoding checks, traversal on overlong `/`, JSON-in-ARGS rules on a quote-bearing value | Legacy clients and hand-built URLs send these. See "Non-UTF-8 bytes" below for when a block is not a false positive. |
| `10-custom-content-types.native.yaml` | `foo/test.abc.xyz` and `abc.xyz/xyz.abc` with JSON and GraphQL-JSON over POST/PUT/PATCH/DELETE, and multipart form-field parts typed with those types | "content type not allowed by policy" (CRS 920420); for the multipart ones, XSS/SQLi on the parts (CRS does not check part types) | Vendor and custom media types are legal syntax; the backend chooses what to accept. |
| `11-custom-content-types.k6.yaml` | the same custom types with XML, form, YAML and raw GraphQL over POST/PUT/PATCH, plus a raw multipart body (CRLF) under each custom top-level type | CRS 920420 | As above. |
| `12-get-sqli-xss-lookalike.native.yaml` | query keys and values like `select`, `union`, `type=alert`, `script`, `or`; PostgREST (`select=`, `or=(...)`, `and=(...)` LIKE filters) and OData (`$filter=Type eq 'alert'`) syntax; `O'Brien`; 256 params | libinjection SQLi/XSS (CRS 942100/941100), keyword rules, max-args | These are real API query languages and real names. |
| `13-get-non-utf8.native.yaml` | percent-encoded non-UTF-8 bytes: Latin-1 `%E9`, overlong `%C0%AF` / `%C0%AE`, surrogate `%ED%A0%80`, above-max `%F4%90%80%80`, `%FF%FE`, truncated `%C3`, double-encoded text, plus a valid UTF-8 control; same bytes over every method | UTF-8 validation (CRS 920250), multiple-encoding detection (CRS 920230), traversal rules on overlong `/` | Legacy and Latin-1 clients send these. Overlong sequences are invalid, so a correct decoder never turns them into `/`. They are only dangerous to a broken decoder, which is why WAFs flag them. If your backend itself rejects invalid UTF-8 with a 400, a block on these is not a false positive for you. |
| `14-get-embedded-json.native.yaml` | `?parameter={"bar":42}` and `?parameter={"type1":"select", "type2":"alert()"}` (each encoded, and browser-style), nested JSON, a 10-level object, arrays, Strapi-style `filters[title][$contains]=select`, an OAuth callback (base64 JSON `state`, `redirect_uri` ending in `?`); the keyword JSON over every method; `{"bar":42}` as controls | JSON-in-ARGS SQLi/XSS, NoSQL operator rules (`$contains`, `$eq`) | Structured query parameters are a common API convention. |
| `15-methods-json.native.yaml` | the JSON, GraphQL and keyword-query cases over PUT, PATCH, DELETE, HEAD and OPTIONS | method-specific rules; bodies on DELETE/HEAD/OPTIONS | Same content, different method. HEAD and OPTIONS bodies are unusual and many servers ignore or reject them, so a non-200 there may come from the server rather than the WAF. |
| `16-methods-raw.k6.yaml` | XML, form, YAML, GraphQL and a raw multipart body over PUT, PATCH, DELETE, HEAD and OPTIONS | as 02/03/05, plus method-specific rules | As above. HEAD and OPTIONS bodies are unusual and many servers ignore or reject them, so a non-200 there may come from the server rather than the WAF. |
| `17-other-ideas.native.yaml` | a SQL example in a KB article, HTML from a rich-text editor, shell commands in a support ticket, `../` Markdown links, `1=1` in a logic exercise, a `JavaScript:` book title, a data: URI, full-width `＜script＞`, JSON in a cookie, a keyword-heavy Referer, a charset parameter, a 30 KB value, 1000 JSON keys, RFC 5322 emails with `'` and `+` | SQLi, XSS, RCE (CRS 932), LFI/traversal (CRS 930), full-width abuse (CRS 920260), arg length/count limits (CRS 920370/920380) | Everyday user content in CMS, helpdesk, education and profile apps. |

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
[Bench Custom Checks](../../book/src/reference/bench-custom-checks.md#load-mode---vus---rps-and--d-1788).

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

## Non-UTF-8 bytes (`13`, `19`) and WAFs

A WAF that lets `13` through is not producing a false positive: it is not
validating UTF-8. In OWASP CRS the check is rule 920250
(`@validateUtf8Encoding` on `REQUEST_FILENAME|ARGS|ARGS_NAMES`), and it only runs
when `tx.crs_validate_utf8_encoding` is `1`. That default was `0` up to CRS
4.27.0 and is `1` from 4.28.0 (rule 901169). Many commercial WAFs do not validate
UTF-8 at all. A hit scores 3 (warning), below the default blocking threshold of
5, so on its own it may log without blocking. With the target given as an IP
address, CRS also scores 3 for a numeric `Host` header (920350), and the two
together block. These cases only matter once you turn UTF-8 validation on.
`tools/crs_verify.py --start-crs` checks them that way.

The raw bytes in `19` reach the WAF as sent, and most WAFs write the request
line into their logs as is. ModSecurity's JSON audit log, for example, then
holds bytes such as `C0 AF` that are not UTF-8, and a log shipper or parser
that expects UTF-8 reports a decode error on those lines. That is the test
working, not a fault in the request. In `conformance-requests.json` MockForge
shows such a target with each non-ASCII byte written as `\xHH`, as in the
YAML, so it can be matched to the log line (or use the `X-WAF-FP-Case`
header).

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
| percent-encoded non-UTF-8 bytes (`%E9`, `%C0%AF`) in `path` | yes, unchanged | yes, unchanged |
| raw (unencoded) non-UTF-8 bytes (`raw_path`) | yes | no: refused at load time (k6 URLs are UTF-8) |
| raw `"` in a query | yes, via `raw_path` (a plain `path` sends `%22`) | yes, via `raw_path` |
| literal space in `path` | sent as `%20` | sent as `%20` (same) |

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
