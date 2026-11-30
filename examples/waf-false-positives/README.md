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

Run from this directory, because the upload checks use relative paths.

**`*.native.yaml`: default executor**

```bash
mockforge bench --conformance --conformance-custom checks/01-json-embedded.native.yaml \
  --target https://your-waf.example.com --export-requests --output results/01
```

**`*.k6.yaml`: k6 executor.** Raw XML, form, YAML and GraphQL bodies need
`--use-k6` today, because the native executor drops a `body` that is not JSON
([#1766](https://github.com/SaaSy-Solutions/mockforge/issues/1766)).

```bash
mockforge bench --conformance --use-k6 --conformance-custom checks/03-xml-embedded.k6.yaml \
  --target https://your-waf.example.com --export-requests --output results/03
```

**`workarounds.sh`: curl, for what the YAML cannot express yet** (two
`Content-Type` lines with a non-JSON body, raw non-UTF-8 bytes, non-JSON bodies
on DELETE/HEAD/OPTIONS, multipart under a custom top-level type).

```bash
TARGET=https://your-waf.example.com ./workarounds.sh
```

Each request carries an `X-WAF-FP-Case: <name>` header so you can match WAF log
lines to cases. `--export-requests` writes every request and response to
`results/<n>/conformance-requests.json`.

## What each file sends, and why a block is a false positive

| File | Sends | Tends to trip | Why a block is a false positive |
|---|---|---|---|
| `01-json-embedded.native.yaml` | JSON whose values embed (i) a 10-level nested object, (ii) multi-level XML with attributes, (iii) 256 URL-encoded pairs, (iv) a multipart body, (v) YAML, (vi) GraphQL | SQLi/XSS keyword rules on JSON string values (`select`, `union`, `alert`, `<script>`), arg-count limits | All of it is string data in a valid JSON document. Nothing is interpreted as SQL or HTML by the backend. |
| `02-urlencoded-embedded.k6.yaml` | form bodies whose fields carry the six payloads, plus a 256-pair body | SQLi/XSS on `ARGS`, max-args (CRS 920380), "multiple encoding" checks on percent-encoded JSON/XML | Ordinary form fields; percent-encoding JSON or XML inside a field is how forms carry structured data. |
| `03-xml-embedded.k6.yaml` | XML with the six payloads in CDATA, a 10-level attributed document, and a SOAP envelope | XSS on `<script>` in CDATA, SQLi on attribute values (`type="alert"`, `status="select"`) | CDATA is literal text by definition, and attribute values are data. |
| `04-multipart-embedded.native.yaml` | multipart/form-data with one part per payload kind (from `bodies/`), including a nested multipart part, over POST/PUT/PATCH/DELETE | multipart strictness checks, XSS/SQLi on part contents, unusual part types | Valid multipart bodies; each part is a well-formed document of its declared type, and parsers accept a nested multipart part. |
| `05-yaml-embedded.k6.yaml` | YAML bodies: a 10-level mapping, plus JSON, XML, 256 pairs, multipart and GraphQL as scalars | content-type allow-lists (YAML is often not allowed), keyword rules on raw bodies | `application/yaml` is a registered type (RFC 9512) and the documents are plain data. |
| `06-graphql.native.yaml` | GraphQL over JSON (query, mutation with embedded variables, batch) and over GET | SQLi on `query`/`where:`, XSS on variables, embedded JSON in a query string | Standard GraphQL transport. `where`, `select`-style names are normal schema vocabulary. |
| `07-graphql-raw.k6.yaml` | raw `application/graphql` bodies on POST/PUT/PATCH | content-type allow-lists, keyword rules | A common, documented GraphQL transport. |
| `08-multiple-content-types.native.yaml` | two `Content-Type` header lines (JSON payload; multipart payload), and comma-separated lists | "Illegal Content-Type header" (CRS 920470), body-processor confusion | The payload matches one of the declared types and the backend parses it. Ambiguous, yes, but not an attack. |
| `09-multiple-content-types.k6.yaml` | comma-separated `Content-Type` lists with XML, form, YAML and GraphQL payloads | CRS 920470, content-type allow-lists | As above. |
| `10-custom-content-types.native.yaml` | `foo/test.abc.xyz` and `abc.xyz/xyz.abc` with JSON and GraphQL-JSON over POST/PUT/PATCH/DELETE, and multipart parts with those types | "content type not allowed by policy" (CRS 920420) | Vendor and custom media types are legal syntax; the backend chooses what to accept. |
| `11-custom-content-types.k6.yaml` | the same custom types with XML, form, YAML and raw GraphQL over POST/PUT/PATCH | CRS 920420 | As above. |
| `12-get-sqli-xss-lookalike.native.yaml` | query keys and values like `select`, `union`, `type=alert`, `script`, `or`; PostgREST (`select=`, `or=(...)`) and OData (`$filter=Type eq 'alert'`) syntax; `O'Brien`; 256 params | libinjection SQLi/XSS (CRS 942100/941100), keyword rules, max-args | These are real API query languages and real names. |
| `13-get-non-utf8.native.yaml` | percent-encoded non-UTF-8 bytes: Latin-1 `%E9`, overlong `%C0%AF` / `%C0%AE`, surrogate `%ED%A0%80`, above-max `%F4%90%80%80`, `%FF%FE`, truncated `%C3`, double-encoded text, plus a valid UTF-8 control; same bytes over every method | UTF-8 validation (CRS 920250), multiple-encoding detection (CRS 920230), traversal rules on overlong `/` | Legacy and Latin-1 clients send these. Overlong sequences are invalid, so a correct decoder never turns them into `/`. They are only dangerous to a broken decoder, which is why WAFs flag them. If your backend itself rejects invalid UTF-8 with a 400, a block on these is not a false positive for you. |
| `14-get-embedded-json.native.yaml` | `?parameter={"bar":42}` (encoded, and browser-style), nested JSON, a 10-level object, arrays, Strapi-style `filters[title][$contains]=select`, base64 JSON `state`; over every method | JSON-in-ARGS SQLi/XSS, NoSQL operator rules (`$contains`, `$eq`) | Structured query parameters are a common API convention. |
| `15-methods-json.native.yaml` | the JSON, GraphQL and keyword-query cases over PUT, PATCH, DELETE, HEAD and OPTIONS | method-specific rules; bodies on DELETE/HEAD/OPTIONS | Same content, different method. HEAD and OPTIONS bodies are unusual and many servers ignore or reject them, so a non-200 there may come from the server rather than the WAF. |
| `16-methods-raw.k6.yaml` | XML, form and YAML bodies over PUT and PATCH | as 02/03/05 | As above. |
| `17-other-ideas.native.yaml` | a SQL example in a KB article, HTML from a rich-text editor, shell commands in a support ticket, `../` Markdown links, `1=1` in a logic exercise, a `JavaScript:` book title, a data: URI, full-width `＜script＞`, JSON in a cookie, a keyword-heavy Referer, a charset parameter, a 30 KB value, 1000 JSON keys, RFC 5322 emails with `'` and `+` | SQLi, XSS, RCE (CRS 932), LFI/traversal (CRS 930), full-width abuse (CRS 920260), arg length/count limits (CRS 920370/920380) | Everyday user content in CMS, helpdesk, education and profile apps. |

## What the CLI supports today

Verified on the wire against a local listener (mockforge 0.3.236, k6 1.4.2; the
code paths involved are unchanged on main).

| Need | native (default) | `--use-k6` | curl (`workarounds.sh`) |
|---|---|---|---|
| JSON body on POST/PUT/PATCH | yes (re-serialized: compact, keys sorted) | yes, as written | yes |
| JSON body on DELETE/HEAD/OPTIONS | yes | no: the body is dropped, and on DELETE/OPTIONS the headers too ([#1766](https://github.com/SaaSy-Solutions/mockforge/issues/1766)) | yes |
| XML/form/YAML/GraphQL body on POST/PUT/PATCH | no, dropped ([#1766](https://github.com/SaaSy-Solutions/mockforge/issues/1766)) | yes, as written | yes |
| XML/form/YAML/GraphQL body on DELETE/HEAD/OPTIONS | no | no | yes |
| multipart uploads (`upload`/`uploads`) | yes, any method | POST only, absolute paths | yes |
| custom `Content-Type` | yes | yes | yes |
| comma-separated `Content-Type` list | yes | yes | yes |
| two `Content-Type` header lines | yes, with a JSON or upload body, using two keys that differ only in case (`Content-Type` and `content-type`); undocumented and the line order varies ([#1767](https://github.com/SaaSy-Solutions/mockforge/issues/1767)) | no | yes |
| percent-encoded non-UTF-8 bytes (`%E9`, `%C0%AF`) | yes, unchanged | yes, unchanged | yes |
| raw (unencoded) non-UTF-8 bytes | no ([#1767](https://github.com/SaaSy-Solutions/mockforge/issues/1767)) | no | yes |
| raw `"` in a query (`?p={"bar":42}`) | sent as `{%22bar%22:42}` | sent raw | yes |
| CRLF bodies (raw multipart) inline | no | no (JS normalizes CR) | yes, from a file |

## Validating and regenerating

`tools/generate.py` writes `checks/` and `bodies/`; `tools/validate.py` parses
every YAML file, every body by its content type, every payload embedded inside a
body (JSON, XML, YAML, form, multipart, GraphQL), and every part file.

```bash
python3 tools/generate.py
pip install pyyaml graphql-core   # graphql-core is optional
python3 tools/validate.py
```
