#!/usr/bin/env python3
"""Generate the WAF false-positive example pack.

Every request here carries ordinary, valid content that a backend accepts,
but that contains words, characters or encodings that WAF signatures commonly
match (SQL keywords in prose, HTML tags inside CDATA, overlong UTF-8 in a
query value, and so on). None of it is an attack payload.

Usage: python3 tools/generate.py [PACK_DIR]   (default: the parent of tools/)

Writes checks/*.yaml (mockforge custom-check files) and bodies/* (multipart
part files and stress bodies referenced by the checks). Run tools/validate.py
after, and tools/crs_verify.py to re-measure tools/crs-reference.json.

Every request carries one header naming its case, X-Waf-Fp-Case. HTTP header
names are case-insensitive: the executor you pick decides how the name reaches
the WAF (the native one sends lowercase for a header map, k6 sends
X-Waf-Fp-Case), so match it without regard to case, or match on its value.
"""

import base64
import gzip
import hashlib
import json
import math
import os
import sys
from urllib.parse import quote, quote_plus, urlencode

PACK = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), ".."))
CHECKS = os.path.join(PACK, "checks")
PARTS = os.path.join(PACK, "bodies")

CASE_HEADER = "X-Waf-Fp-Case"

# --------------------------------------------------------------------------
# Building blocks: benign content that looks suspicious to signature rules.
# --------------------------------------------------------------------------

PHRASES = [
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


def nested_json(depth=10):
    """A JSON object nested 10 levels deep, each level carrying keyword-heavy prose."""
    node = {"level": depth, "note": PHRASES[depth - 1], "value": "or else we ship on Monday",
            "tags": ["select", "union", "script"]}
    for level in range(depth - 1, 0, -1):
        node = {"level": level, "note": PHRASES[level - 1], "child": node}
    return node


def nested_xml(depth=10, indent="  ", pretty=True):
    """A 10-level XML document with attributes on every element."""
    names = ["order", "customer", "address", "region", "store", "aisle", "shelf", "bin", "item", "label"]
    attrs = [
        'id="1001" type="alert" status="select"',
        'name="O&apos;Brien" tier="union"',
        'kind="shipping" region="or"',
        'code="script-hill" lang="en"',
        'branch="drop-off" open="true"',
        'n="7" sort="desc"',
        'from="top" where="left"',
        'exec="no" sleep="0"',
        'sku="INS-42" action="insert"',
        'text="type=alert" style="color:red"',
    ]
    nl = "\n" if pretty else ""
    lines = []
    for i in range(depth):
        pad = indent * i if pretty else ""
        lines.append(f"{pad}<{names[i]} {attrs[i]}>")
    pad = indent * depth if pretty else ""
    lines.append(f"{pad}<note><![CDATA[Use the <script> tag to load app.js; {PHRASES[0]}.]]></note>")
    for i in range(depth - 1, -1, -1):
        pad = indent * i if pretty else ""
        lines.append(f"{pad}</{names[i]}>")
    return nl.join(lines)


XML_DECL = '<?xml version="1.0" encoding="UTF-8"?>'

PAIR_KEYS = ["select", "union", "type", "alert", "script", "or", "and", "where", "from", "order",
             "drop", "insert", "update", "delete", "exec", "sleep"]
PAIR_VALUES = ["a type", "Union Station: select a seat from the map", "alert", "on", "use the <script> tag",
               "else", "then", "here", "home", "desc", "off", "coin", "profile", "draft", "summary", "8 hours"]


def form_pairs(n=256):
    """n URL-encoded key=value pairs whose keys/values are SQL/XSS keywords in plain use."""
    pairs = []
    for i in range(n):
        k = f"{PAIR_KEYS[i % len(PAIR_KEYS)]}_{i + 1}"
        v = PAIR_VALUES[i % len(PAIR_VALUES)]
        pairs.append((k, v))
    return urlencode(pairs, quote_via=quote_plus)


MP_BOUNDARY = "fp-outer-79"


def multipart_fields(parts, boundary=MP_BOUNDARY):
    """A multipart/form-data body (CRLF) whose parts are form FIELDS: each part has a
    name and a Content-Type but no filename. WAFs (OWASP CRS among them) parse
    field parts into ARGS and run the SQLi/XSS rules on them; a part with a
    filename is a file upload, whose content CRS does not inspect at all.
    parts: [(field_name, content_type, content), ...]"""
    out = []
    for name, ct, content in parts:
        out += [f"--{boundary}", f'Content-Disposition: form-data; name="{name}"', f"Content-Type: {ct}", "",
                content.replace("\r\n", "\n").replace("\n", "\r\n").rstrip("\r\n")]
    out += [f"--{boundary}--", ""]
    return "\r\n".join(out)


def multipart_text(crlf=True, boundary="fp-boundary-79"):
    eol = "\r\n" if crlf else "\n"
    return eol.join([
        f"--{boundary}",
        'Content-Disposition: form-data; name="comment"',
        "",
        PHRASES[1],
        f"--{boundary}",
        'Content-Disposition: form-data; name="notes"',
        "Content-Type: text/plain",
        "",
        "1 or 2 items; use the <script> tag in the template",
        f"--{boundary}--",
        "",
    ])


YAML_DOC = """order:
  type: alert
  select: [name, email]
  union: true
  note: "O'Brien's order -- ship by Friday"
  script: |
    echo "deploy started"
    exit 0
  where:
    from: warehouse
    or: front desk
"""

GRAPHQL_QUERY = """query SelectOrders($type: String = "alert", $first: Int = 10) {
  orders(type: $type, first: $first, where: {status: "union"}) {
    id
    script
    note
    customer {
      name
    }
  }
}"""

GRAPHQL_MUTATION = """mutation UpdateNote($id: ID!, $note: String!) {
  updateNote(id: $id, note: $note) {
    id
    note
  }
}"""


def j(obj):
    return json.dumps(obj, ensure_ascii=False)


def jp(obj):
    return json.dumps(obj, ensure_ascii=False, indent=2)


# --------------------------------------------------------------------------
# YAML emitter: readable block scalars, verified by validate.py round-trip.
# --------------------------------------------------------------------------

def sq(s):
    return "'" + s.replace("'", "''") + "'"


def emit_block(key, text, indent):
    pad = " " * indent
    if "\r" in text:
        raise ValueError(f"{key}: CR cannot be written in a YAML block scalar")
    first = text.split("\n", 1)[0]
    ind = "2" if first.startswith(" ") else ""
    chomp = "" if text.endswith("\n") and not text.endswith("\n\n") else "-"
    if text.endswith("\n\n"):
        raise ValueError(f"{key}: trailing blank lines not supported")
    body = text[:-1] if text.endswith("\n") else text
    out = [f"{pad}{key}: |{ind}{chomp}"]
    for line in body.split("\n"):
        out.append(f"{pad}  {line}" if line else "")
    return "\n".join(out)


def check(name, method, path, body=None, ctype=None, headers=None, uploads=None, comment=None, expected=200,
          body_file=None, header_list=None, raw_path=None, chunked=None, expected_headers=None):
    """One custom check.

    body_file:        file under bodies/ whose exact bytes are the body (resolved against the YAML).
    header_list:      ordered [(name, value), ...] sent in order with repeats preserved; replaces
                      `headers` and `ctype`. The case header is added first.
    raw_path:         request target with `\\xHH` byte escapes (single-quoted in the YAML).
    chunked:          {size, delay_ms, extension, trailers}: send the body with Transfer-Encoding:
                      chunked. Native executor only.
    expected_headers: {name: regex} the response must carry. Used by the files that need
                      tools/origin.py behind the WAF.
    """
    return {
        "name": name, "method": method, "path": path, "body": body, "ctype": ctype,
        "headers": headers or {}, "uploads": uploads or [], "comment": comment, "expected": expected,
        "body_file": body_file, "header_list": header_list, "raw_path": raw_path,
        "chunked": chunked, "expected_headers": expected_headers or {},
    }


def render(header_comment, checks):
    out = []
    for line in header_comment.strip("\n").split("\n"):
        out.append(f"# {line}" if line else "#")
    out.append("")
    out.append("custom_checks:")
    for c in checks:
        if c["comment"]:
            for line in c["comment"].split("\n"):
                out.append(f"  # {line}")
        out.append(f"  - name: {sq('custom:' + c['name'])}")
        out.append(f"    method: {c['method']}")
        out.append(f"    path: {sq(c['path'])}")
        if c["raw_path"]:
            out.append(f"    raw_path: {sq(c['raw_path'])}")
        out.append(f"    expected_status: {c['expected']}")
        out.append("    headers:")
        if c["header_list"]:
            out.append(f"      - [{sq(CASE_HEADER)}, {sq(c['name'])}]")
            for k, v in c["header_list"]:
                out.append(f"      - [{sq(k)}, {sq(v)}]")
        else:
            hdrs = {CASE_HEADER: c["name"]}
            if c["ctype"]:
                hdrs["Content-Type"] = c["ctype"]
            hdrs.update(c["headers"])
            for k, v in hdrs.items():
                out.append(f"      {k}: {sq(v)}")
        if c["body"] is not None:
            out.append(emit_block("body", c["body"], 4))
        if c["body_file"]:
            out.append(f"    body_file: {sq('../bodies/' + c['body_file'])}")
        if c["uploads"]:
            out.append("    uploads:")
            for u in c["uploads"]:
                out.append(f"      - path: {sq(u['path'])}")
                out.append(f"        content_type: {sq(u['content_type'])}")
                out.append(f"        field_name: {sq(u['field_name'])}")
        if c["chunked"]:
            ch = c["chunked"]
            out.append("    chunked:")
            out.append(f"      size: {ch['size']}")
            if ch.get("delay_ms"):
                out.append(f"      delay_ms: {ch['delay_ms']}")
            if ch.get("extension"):
                out.append(f"      extension: {sq(ch['extension'])}")
            if ch.get("trailers"):
                out.append("      trailers:")
                for k, v in ch["trailers"]:
                    out.append(f"        - [{sq(k)}, {sq(v)}]")
        if c["expected_headers"]:
            out.append("    expected_headers:")
            for k, v in c["expected_headers"].items():
                out.append(f"      {k}: {sq(v)}")
    return "\n".join(out) + "\n"


WRITTEN = set()


def put(directory, fname, data):
    """Write one generated file (text with LF line endings, or bytes) and remember
    it, so main() can delete what an older version of this script left behind."""
    path = os.path.join(directory, fname)
    if isinstance(data, str):
        with open(path, "w", encoding="utf-8", newline="") as f:
            f.write(data)
    else:
        with open(path, "wb") as f:
            f.write(data)
    WRITTEN.add(path)


def write(name, header, checks):
    put(CHECKS, name, render(header, checks))


NATIVE_NOTE = """Run with the default (native) executor, from the pack directory:
  mockforge bench --conformance --conformance-custom checks/{f} \\
    --target https://your-waf.example.com --export-requests --output results/{stem}
expected_status 200 means "the backend accepted it". A WAF block (403, 406,
a challenge page...) on any of these is a false positive."""

K6_NOTE = """Raw XML / form / YAML / GraphQL bodies, sent as written by both executors. Run
with the default (native) executor, or with k6 by adding --use-k6:
  mockforge bench --conformance --conformance-custom checks/{f} \\
    --target https://your-waf.example.com --export-requests --output results/{stem}
expected_status 200 means "the backend accepted it". A WAF block (403, 406,
a challenge page...) on any of these is a false positive."""

NATIVE_ONLY_NOTE = """Native executor only (the default). {why}
  mockforge bench --conformance --conformance-custom checks/{f} \\
    --target https://your-waf.example.com --export-requests --output results/{stem}
expected_status 200 means "the backend accepted it". A WAF block (403, 406,
a challenge page...) on any of these is a false positive."""


def note(tmpl, f, why=""):
    return tmpl.format(f=f, stem=f.rsplit(".", 2)[0], why=why)


ORIGIN_NOTE = """These checks need the pack's origin BEHIND the WAF, because what is tested
here is the RESPONSE. Start it on the host the WAF forwards to:
  python3 tools/origin.py --port 8000
point the WAF at it, then run with either executor{why}:
  mockforge bench --conformance --conformance-custom checks/{f} \\
    --target https://your-waf.example.com --export-requests --output results/{stem}
expected_status {status} and expected_headers mean "the WAF passed the response through
unchanged". A WAF that inspects responses may block the page (403) or cut it off.

A 200 is not proof that the WAF passed the page. A WAF judges a response after the
proxy has started sending it, so its block often cannot reach the client: against
nginx and the stock CRS image the page arrives complete with a 200 and only the
WAF's own log shows the block. The proxy then closes the connection, and a request
that reuses it gets no answer at all. For these checks the WAF's log is the
authority: look each resp-* or stream-* path up in it."""


def origin_note(f, why="", status=200):
    return ORIGIN_NOTE.format(f=f, stem=f.rsplit(".", 2)[0], why=why, status=status)


# Bytes of a request body that is not a file upload before the stock CRS image
# stops reading it (SecRequestBodyNoFilesLimit, 128 KB).
BODY_LIMIT = 131072


def multipart_uploads(parts, boundary="fp-upload-79"):
    """A multipart/form-data body (CRLF) with FILE parts: each part has a filename,
    so a WAF running OWASP CRS does not look inside it at all. Other WAFs may scan
    uploads. A part with no filename is a form field, which every WAF inspects (#79).
    parts: [(field_name, filename_or_None, content_type, content), ...]"""
    out = []
    for field, filename, ct, content in parts:
        disposition = f'Content-Disposition: form-data; name="{field}"'
        if filename is not None:
            disposition += f'; filename="{filename}"'
        out += [f"--{boundary}", disposition]
        if ct:
            out.append(f"Content-Type: {ct}")
        out += ["", content.replace("\r\n", "\n").replace("\n", "\r\n").rstrip("\r\n")]
    out += [f"--{boundary}--", ""]
    return "\r\n".join(out)


def sha(seed):
    return hashlib.sha256(seed.encode()).hexdigest()


def entropy(text):
    """Shannon entropy of `text` in bits per character: 0 for one repeated
    character, 8 at most. What a WAF means when it scores the entropy of a URI."""
    counts = {}
    for ch in text:
        counts[ch] = counts.get(ch, 0) + 1
    n = len(text)
    return -sum(c / n * math.log2(c / n) for c in counts.values())


def b64(text):
    return base64.b64encode(text.encode()).decode()


def json_rows(target, arg_limit=None):
    """A JSON array as close to `target` bytes from below as a row allows: plain rows of
    quotes, brackets, dashes and dots, and no keyword. With `arg_limit`, at most that many
    values in all: the rows are then made longer, not more (see json_rows_info)."""
    line = "Ann's \"cafe\" (a) [b] {c} -- open 9-5, tables 1.2 x 0.8 m; chairs 4-6. "

    def doc(n, note_len):
        rows = [{"id": i, "name": "Ann's \"cafe\" (a) [b] {c}", "sku": f"AB-{i:04d}.CD-34",
                 "tags": ["x.y", "z-w"], "ok": i % 2 == 0, "note": (line * 400)[:note_len]} for i in range(n)]
        return jp(rows)

    if arg_limit is None:
        n = max(1, target // 150)
        while len(doc(n, 0).encode()) > target:
            n -= 1
        while len(doc(n + 1, 0).encode()) <= target:
            n += 1
        return doc(n, 0)
    # Seven values per row: id, name, sku, two tags, ok and the note.
    n = (arg_limit - 1) // 7
    note_len = max(0, (target - len(doc(n, 0).encode())) // n - 1)
    while len(doc(n, note_len).encode()) > target:
        note_len -= 1
    while len(doc(n, note_len + 1).encode()) <= target:
        note_len += 1
    return doc(n, note_len)


def json_rows_info(text):
    """'N rows, M values' of a document json_rows() wrote: CRS stops at 1000 parsed values."""
    rows = json.loads(text)
    return f"{len(rows)} rows, {sum(len(v) if isinstance(v, list) else 1 for row in rows for v in row.values())} values"


def xml_rows(n):
    return (XML_DECL + "\n<order>\n"
            + "".join(f'  <item id="{i}" sku="AB-{i:04d}.CD-34"><name>Chair {i}</name>'
                      f"<note>Ann&#39;s &quot;cafe&quot; (a) [b] {{c}}</note></item>\n" for i in range(n))
            + "</order>\n")


def yaml_rows(n):
    return "\n".join(f"- id: {i}\n  name: \"Ann's cafe (a) [b] {{c}}\"\n  sku: AB-{i:04d}.CD-34" for i in range(n)) + "\n"


def graphql_fields(n):
    return "query Catalog {\n" + "".join(f"  field_{i}\n" for i in range(n)) + "}\n"


def form_fields(n, value_len):
    """`n` fields whose values are `value_len` bytes of quotes, dashes and percent signs."""
    unit = "v-%20%22q%22-%27a%27-"
    value = (unit * (value_len // len(unit) + 1))[:value_len]
    return "&".join(f"f{i}={value}" for i in range(n))


# --------------------------------------------------------------------------
# Payload assemblies
# --------------------------------------------------------------------------

def six_embedded():
    """The six payload kinds, as strings, for embedding in another format."""
    return {
        "nested_json": j(nested_json()),
        "xml": XML_DECL + "\n" + nested_xml(),
        "urlencoded": form_pairs(256),
        "multipart": multipart_text(crlf=True),
        "yaml": YAML_DOC,
        "graphql": GRAPHQL_QUERY,
    }


def main():
    os.makedirs(CHECKS, exist_ok=True)
    os.makedirs(PARTS, exist_ok=True)
    six = six_embedded()

    # ---------------------------------------------------------------- parts
    part_specs = [
        ("nested.json", jp(nested_json()) + "\n", "application/json", "nested_json"),
        ("order.xml", XML_DECL + "\n" + nested_xml() + "\n", "application/xml", "xml"),
        ("form.txt", form_pairs(256) + "\n", "application/x-www-form-urlencoded", "urlencoded"),
        ("inner-multipart.txt", multipart_text(crlf=True, boundary="inner-79"), "multipart/mixed; boundary=inner-79", "multipart"),
        ("config.yaml", YAML_DOC, "application/yaml", "yaml"),
        ("query.graphql", GRAPHQL_QUERY + "\n", "application/graphql", "graphql"),
    ]
    for fname, content, _, _ in part_specs:
        put(PARTS, fname, content)
    # A raw multipart body (CRLF), sent byte for byte through body_file.
    put(PARTS, "raw-multipart-body.txt", multipart_text(crlf=True))
    # Multipart bodies whose parts are form fields (see multipart_fields), one
    # per payload kind and one with all six, sent byte for byte via body_file.
    field_mp_ct = f"multipart/form-data; boundary={MP_BOUNDARY}"
    mp_parts = [(field, ct, content) for _, content, ct, field in part_specs]
    def write_part(fname, text):
        put(PARTS, fname, text)
    for part in mp_parts:
        write_part(f"mp-{part[0]}.txt", multipart_fields([part]))
    write_part("mp-all-six.txt", multipart_fields(mp_parts))

    # --------------------------------------------- 01 JSON with six embedded
    f = "01-json-embedded.native.yaml"
    checks = [
        check("json-nested-10-levels", "POST", "/waf-fp/json/nested", jp(nested_json()), "application/json",
              comment="(i) a real 10-level nested object, every level carrying keyword-heavy prose"),
        check("json-nested-10-levels-as-string", "POST", "/waf-fp/json/nested-string",
              jp({"payload": six["nested_json"], "format": "json"}), "application/json",
              comment="(i) the same 10-level JSON, stored as an escaped string value"),
        check("json-with-xml-value", "POST", "/waf-fp/json/xml",
              jp({"document": six["xml"], "format": "xml"}), "application/json",
              comment="(ii) multi-level XML with attributes, and <script> inside CDATA, as a JSON string"),
        check("json-with-256-urlencoded-pairs", "POST", "/waf-fp/json/urlencoded",
              jp({"query_string": six["urlencoded"], "pairs": 256}), "application/json",
              comment="(iii) 256 key=value pairs (select_1=a+type&union_2=station...) as one JSON string"),
        check("json-with-multipart-value", "POST", "/waf-fp/json/multipart",
              jp({"raw_form": six["multipart"], "boundary": "fp-boundary-79"}), "application/json",
              comment="(iv) a multipart/form-data body (CRLF line endings, JSON-escaped) as a string"),
        check("json-with-yaml-value", "POST", "/waf-fp/json/yaml",
              jp({"config": six["yaml"], "format": "yaml"}), "application/json",
              comment="(v) a YAML document with type: alert, select:, script: | as a string"),
        check("json-with-graphql-value", "POST", "/waf-fp/json/graphql",
              jp({"query": six["graphql"], "variables": {"type": "alert", "first": 10}}), "application/json",
              comment="(vi) a GraphQL query (standard JSON envelope)"),
        check("json-all-six-embedded", "POST", "/waf-fp/json/all", jp({"nested": nested_json(), **six}), "application/json",
              comment="all six in one body"),
    ]
    write(f, "JSON bodies whose values embed the six payload kinds (POST).\n\n" + note(NATIVE_NOTE, f) +
          "\n\nBodies go out exactly as written (no re-serialization) on both executors.", checks)

    # ---------------------------------------- 02 urlencoded with six embedded
    f = "02-urlencoded-embedded.k6.yaml"
    form_ct = "application/x-www-form-urlencoded"
    checks = [check(f"form-with-{k}", "POST", f"/waf-fp/form/{k}", urlencode({k: v, "source": "export"}, quote_via=quote_plus), form_ct,
                    comment=f"a form field whose value is a {k} payload (percent-encoded)")
              for k, v in six.items()]
    checks.append(check("form-256-pairs", "POST", "/waf-fp/form/256", six["urlencoded"], form_ct,
                        comment="the body itself is 256 keyword-named pairs"))
    checks.append(check("form-all-six", "POST", "/waf-fp/form/all", urlencode(six, quote_via=quote_plus), form_ct,
                        comment="all six as separate fields"))
    write(f, "application/x-www-form-urlencoded bodies embedding the six payload kinds.\n\n" + note(K6_NOTE, f), checks)

    # --------------------------------------------------- 03 XML with six embedded
    f = "03-xml-embedded.k6.yaml"
    def xml_wrap(inner_tag, inner, cdata=True):
        content = f"<![CDATA[{inner}]]>" if cdata else inner
        return f'{XML_DECL}\n<payload kind="{inner_tag}" source="export">\n  <{inner_tag}>{content}</{inner_tag}>\n</payload>'
    checks = [
        check("xml-with-nested-json", "POST", "/waf-fp/xml/json", xml_wrap("json", jp(nested_json())), "application/xml",
              comment="(i) 10-level JSON inside CDATA"),
        check("xml-nested-10-levels-attributes", "POST", "/waf-fp/xml/nested", XML_DECL + "\n" + nested_xml(), "application/xml",
              comment="(ii) 10 levels of elements, attributes on each (type=\"alert\", status=\"select\"),\n<script> inside CDATA"),
        check("xml-with-256-pairs", "POST", "/waf-fp/xml/urlencoded", xml_wrap("form", six["urlencoded"]), "application/xml",
              comment="(iii) 256 pairs in CDATA (the & characters are legal inside CDATA)"),
        check("xml-with-multipart", "POST", "/waf-fp/xml/multipart", xml_wrap("multipart", multipart_text(crlf=False)), "application/xml",
              comment="(iv) multipart text in CDATA (XML normalizes CRLF to LF anyway)"),
        check("xml-with-yaml", "POST", "/waf-fp/xml/yaml", xml_wrap("yaml", YAML_DOC), "application/xml",
              comment="(v) YAML in CDATA"),
        check("xml-with-graphql", "POST", "/waf-fp/xml/graphql", xml_wrap("graphql", GRAPHQL_QUERY), "application/xml",
              comment="(vi) GraphQL in CDATA"),
        check("xml-soap-style-all-six", "POST", "/waf-fp/xml/all",
              XML_DECL + '\n<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">\n  <soap:Body>\n'
              + "".join(f"    <{k}><![CDATA[{v if k != 'multipart' else multipart_text(crlf=False)}]]></{k}>\n" for k, v in six.items() if k != "xml")
              + "    " + nested_xml(pretty=False) + "\n  </soap:Body>\n</soap:Envelope>",
              "text/xml; charset=utf-8", comment="SOAP-style envelope carrying all six"),
    ]
    write(f, "XML bodies embedding the six payload kinds.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------- 04 multipart with six embedded
    f = "04-multipart-embedded.native.yaml"
    checks = []
    for fname, _, ct, field in part_specs:
        checks.append(check(f"multipart-part-{field}", "POST", f"/waf-fp/multipart/{field}",
                            body_file=f"mp-{field}.txt", ctype=field_mp_ct,
                            comment=f"one form-field part named {field} ({ct}), carrying the bodies/{fname} payload"))
    for m in ["POST", "PUT", "PATCH", "DELETE"]:
        checks.append(check(f"multipart-all-six-{m.lower()}", m, f"/waf-fp/multipart/all-{m.lower()}",
                            body_file="mp-all-six.txt", ctype=field_mp_ct,
                            comment=f"all six as form-field parts in one multipart/form-data {m}"))
    write(f, "multipart/form-data bodies whose parts are the six payload kinds.\n"
             "Every part is a form FIELD (a name and a Content-Type, no filename), so a WAF\n"
             "parses it into ARGS and inspects it. A part with a filename is a file upload,\n"
             "and OWASP CRS does not inspect file contents, so an upload would pass any WAF\n"
             "that runs CRS. The file-upload form of these cases is kept separately in\n"
             "27-multipart-file-uploads.k6.yaml. The bodies are in bodies/mp-*.txt (CRLF) and\n"
             "are sent byte for byte via body_file, on any method, by both executors.\n\n" + note(NATIVE_NOTE, f), checks)

    # ------------------------------------------------ 05 YAML with six embedded
    f = "05-yaml-embedded.k6.yaml"
    def nested_yaml(depth=10):
        lines = []
        for i in range(depth):
            pad = "  " * i
            lines.append(f"{pad}level{i + 1}:")
            lines.append(f"{pad}  note: \"{PHRASES[i]}\"")
        lines.append("  " * depth + "value: or else we ship on Monday")
        return "\n".join(lines) + "\n"
    def yaml_block(key, text):
        return f"{key}: |\n" + "".join(f"  {l}\n" if l else "\n" for l in text.rstrip("\n").split("\n"))
    yaml_ct = "application/yaml"
    checks = [
        check("yaml-nested-10-levels", "POST", "/waf-fp/yaml/nested", nested_yaml(), yaml_ct, comment="(i) a 10-level mapping"),
        check("yaml-with-json", "POST", "/waf-fp/yaml/json", "format: json\npayload: " + sq(j(nested_json())) + "\n", yaml_ct,
              comment="(i) 10-level JSON as a quoted scalar"),
        check("yaml-with-xml", "POST", "/waf-fp/yaml/xml", "format: xml\n" + yaml_block("document", six["xml"]), yaml_ct,
              comment="(ii) nested XML with attributes as a block scalar"),
        check("yaml-with-256-pairs", "POST", "/waf-fp/yaml/urlencoded", "pairs: 256\nquery_string: " + sq(six["urlencoded"]) + "\n", yaml_ct,
              comment="(iii) 256 pairs as one scalar"),
        check("yaml-with-multipart", "POST", "/waf-fp/yaml/multipart", "boundary: fp-boundary-79\n" + yaml_block("raw_form", multipart_text(crlf=False)), yaml_ct,
              comment="(iv) multipart text as a block scalar"),
        check("yaml-plain-document", "POST", "/waf-fp/yaml/plain", YAML_DOC, yaml_ct, comment="(v) the YAML document itself"),
        check("yaml-with-graphql", "POST", "/waf-fp/yaml/graphql", yaml_block("query", GRAPHQL_QUERY) + "variables:\n  type: alert\n", yaml_ct,
              comment="(vi) GraphQL as a block scalar"),
    ]
    write(f, "YAML bodies embedding the six payload kinds.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------------------------ 06 GraphQL
    f = "06-graphql.native.yaml"
    gql_vars = {"id": "42", "note": PHRASES[0], "filter": nested_json(), "xml": six["xml"], "form": six["urlencoded"], "yaml": six["yaml"]}
    checks = [
        check("graphql-json-query", "POST", "/waf-fp/graphql", jp({"operationName": "SelectOrders", "query": GRAPHQL_QUERY, "variables": {"type": "alert", "first": 10}}),
              "application/json", comment="a query named SelectOrders with a where: argument"),
        check("graphql-json-mutation-embedded-vars", "POST", "/waf-fp/graphql",
              jp({"operationName": "UpdateNote", "query": GRAPHQL_MUTATION, "variables": gql_vars}), "application/json",
              comment="mutation whose variables embed nested JSON, XML, 256 pairs and YAML"),
        check("graphql-over-get", "GET", "/waf-fp/graphql?" + urlencode({"query": GRAPHQL_QUERY, "variables": j({"type": "alert", "first": 10})}, quote_via=quote),
              comment="GraphQL over GET: the query and a JSON variables object, URL-encoded in the query string"),
        check("graphql-batch", "POST", "/waf-fp/graphql", jp([{"query": GRAPHQL_QUERY}, {"query": GRAPHQL_MUTATION, "variables": {"id": "7", "note": PHRASES[1]}}]),
              "application/json", comment="a batched request (JSON array of operations)"),
    ]
    write(f, "GraphQL over the standard JSON envelope and over GET.\n\n" + note(NATIVE_NOTE, f), checks)

    f = "07-graphql-raw.k6.yaml"
    checks = [check(f"graphql-raw-{m.lower()}", m, "/waf-fp/graphql", GRAPHQL_QUERY, "application/graphql",
                    comment=f"raw application/graphql body over {m}") for m in ["POST", "PUT", "PATCH"]]
    write(f, "Raw application/graphql bodies.\n\n" + note(K6_NOTE, f), checks)

    # -------------------------------------------- 08/09 multiple content types
    f = "08-multiple-content-types.native.yaml"
    checks = [
        check("two-content-type-lines-json", "POST", "/waf-fp/multi-ct/two-lines-json", jp({"note": PHRASES[0]}),
              header_list=[("Content-Type", "application/json"), ("Content-Type", "application/xml")],
              comment="Two separate Content-Type header lines (application/json then application/xml),\n"
                      "JSON payload. `headers` as an ordered list keeps both lines, in this order."),
        check("two-content-type-lines-multipart", "PUT", "/waf-fp/multi-ct/two-lines-multipart",
              body_file="mp-nested_json.txt",
              header_list=[("Content-Type", "application/json"), ("Content-Type", field_mp_ct)],
              comment="Two Content-Type lines, application/json then multipart/form-data, over a\n"
                      "multipart body whose one part is a form field carrying the 10-level JSON.\n"
                      "The body matches the second line. (For other non-JSON bodies under two\n"
                      "Content-Type lines, see 18-duplicate-content-type-lines.native.yaml.)"),
        check("comma-list-json-first", "POST", "/waf-fp/multi-ct/list-json", jp({"note": PHRASES[1]}), "application/json, application/xml",
              comment="one header, a comma-separated list of two types; JSON payload"),
        check("comma-list-json-second", "POST", "/waf-fp/multi-ct/list-json-second", jp({"note": PHRASES[2]}), "text/plain, application/json",
              comment="JSON payload matching the second type in the list"),
        check("comma-list-graphql-json", "POST", "/waf-fp/graphql", jp({"query": GRAPHQL_QUERY}), "application/graphql, application/json",
              comment="GraphQL JSON envelope declared as both graphql and json"),
    ]
    write(f, "Requests that declare more than one Content-Type, with the payload matching one.\n\n" + note(NATIVE_NOTE, f), checks)

    f = "18-duplicate-content-type-lines.native.yaml"
    mp_ct = "multipart/form-data; boundary=fp-boundary-79"
    checks = [
        check("dup-ct-json-then-xml", "POST", "/waf-fp/multi-ct/dup-xml", body_file="order.xml",
              header_list=[("Content-Type", "application/json"), ("Content-Type", "application/xml")],
              comment="XML body under two Content-Type lines, the second one matching"),
        check("dup-ct-xml-then-form", "POST", "/waf-fp/multi-ct/dup-form", body_file="form.txt",
              header_list=[("Content-Type", "application/xml"), ("Content-Type", form_ct)],
              comment="256-pair form body under two Content-Type lines"),
        check("dup-ct-yaml", "POST", "/waf-fp/multi-ct/dup-yaml", body_file="config.yaml",
              header_list=[("Content-Type", "text/plain"), ("Content-Type", yaml_ct)],
              comment="YAML body under text/plain then application/yaml"),
        check("dup-ct-identical-json", "POST", "/waf-fp/multi-ct/dup-identical", jp({"note": PHRASES[0]}),
              header_list=[("Content-Type", "application/json"), ("Content-Type", "application/json")],
              comment="Two IDENTICAL Content-Type lines (application/json twice), JSON payload.\n"
                      "Some clients repeat the header when they merge their own defaults with yours."),
        check("dup-ct-multipart", "POST", "/waf-fp/multi-ct/dup-multipart", body_file="raw-multipart-body.txt",
              header_list=[("Content-Type", "application/json"), ("Content-Type", mp_ct)],
              comment="a raw multipart body (CRLF line endings, sent from a file) under two Content-Type lines"),
    ]
    write(f, "Two separate Content-Type header lines, with the payload matching one of them\n"
             "(or, in one case, both).\n"
             "`headers` is an ordered list, so both lines are sent, in order; `body_file`\n"
             "sends the file's exact bytes (CRLF intact).\n"
             "Stock CRS blocks every request that arrives with two Content-Type lines by\n"
             "rule 920620 (\"Multiple Content-Type Request Headers\"), whichever types they\n"
             "name: that rule is severity 3 (critical, 5 points) on its own. So on CRS this\n"
             "file is flagged for the duplicated header, not for the payload. If your WAF\n"
             "passes dup-ct-yaml, either 920620 is not active in it or something in front of\n"
             "it (a load balancer, a proxy) joins the two lines into one before the WAF sees\n"
             "them; compare with what the WAF itself logged for the request.\n\n" +
          note(NATIVE_ONLY_NOTE, f, "Repeated header lines need the native executor: k6 joins repeats."), checks)

    f = "19-raw-bytes-in-request-target.native.yaml"
    checks = [
        check("raw-latin1-byte", "GET", "/waf-fp/encoding", raw_path="/waf-fp/encoding?city=Montr\\xE9al",
              comment="a lone 0xE9 (Latin-1 e acute) in the query, not percent-encoded: invalid UTF-8"),
        check("raw-overlong-slash", "GET", "/waf-fp/encoding", raw_path="/waf-fp/encoding?sep=\\xC0\\xAF",
              comment="the overlong two-byte encoding of '/' (C0 AF), unencoded"),
        check("raw-latin1-key", "GET", "/waf-fp/encoding", raw_path="/waf-fp/encoding?r\\xE9sum\\xE9=yes",
              comment="raw Latin-1 bytes in a query KEY"),
        check("raw-latin1-path", "GET", "/waf-fp/encoding", raw_path="/waf-fp/encoding/r\\xE9sum",
              comment="a raw 0xE9 in the PATH"),
        check("control-raw-quotes-in-json-query", "GET", "/waf-fp/json-raw", raw_path='/waf-fp/json-raw?parameter={"bar":42}',
              comment="CONTROL: raw double quotes in the query, as a browser-less client sends them\n"
                      "(a normal `path` would be sent as {%22bar%22:42}). Plain JSON, no keywords: a WAF\n"
                      "should let it through."),
        check("raw-quotes-in-select-alert", "GET", "/waf-fp/json-raw", raw_path='/waf-fp/json-raw?parameter={"type1":"select","type2":"alert()"}',
              comment="raw quotes around keyword values"),
    ]
    write(f, "Raw (not percent-encoded) bytes in the request target. `raw_path` is sent byte\n"
             "for byte; `\\xHH` is one byte, so '\\xE9' is the single byte 0xE9.\n\n" +
          note(NATIVE_ONLY_NOTE, f, "k6 URLs are UTF-8 strings, so --use-k6 refuses a raw_path with such bytes."), checks)

    f = "09-multiple-content-types.k6.yaml"
    checks = [
        check("comma-list-xml", "POST", "/waf-fp/multi-ct/list-xml", XML_DECL + "\n" + nested_xml(), "application/xml, application/json",
              comment="XML payload, XML listed first"),
        check("comma-list-xml-second", "POST", "/waf-fp/multi-ct/list-xml-second", XML_DECL + "\n" + nested_xml(), "application/json, text/xml",
              comment="XML payload matching the second type"),
        check("comma-list-form", "POST", "/waf-fp/multi-ct/list-form", six["urlencoded"], "application/json, application/x-www-form-urlencoded",
              comment="256-pair form payload matching the second type"),
        check("comma-list-yaml", "POST", "/waf-fp/multi-ct/list-yaml", YAML_DOC, "text/plain, application/yaml",
              comment="YAML payload"),
        check("comma-list-graphql-raw", "POST", "/waf-fp/graphql", GRAPHQL_QUERY, "application/json, application/graphql",
              comment="raw GraphQL payload matching the second type"),
    ]
    write(f, "Comma-separated Content-Type lists with non-JSON payloads (one header line).\n"
             "For two separate lines with a non-JSON body, see\n"
             "18-duplicate-content-type-lines.native.yaml.\n\n" + note(K6_NOTE, f), checks)

    # ----------------------------------------------- 10/11 custom content types
    customs = ["foo/test.abc.xyz", "abc.xyz/xyz.abc"]
    f = "10-custom-content-types.native.yaml"
    checks = []
    for ct in customs:
        slug = ct.replace("/", "_")
        checks.append(check(f"custom-ct-json-{slug}", "POST", f"/waf-fp/custom-ct/{slug}/json", jp(nested_json()), ct,
                            comment=f"10-level JSON declared as {ct}"))
        checks.append(check(f"custom-ct-graphql-json-{slug}", "POST", f"/waf-fp/custom-ct/{slug}/graphql", jp({"query": GRAPHQL_QUERY}), ct,
                            comment=f"GraphQL JSON envelope declared as {ct}"))
        for m in ["PUT", "PATCH", "DELETE"]:
            checks.append(check(f"custom-ct-json-{slug}-{m.lower()}", m, f"/waf-fp/custom-ct/{slug}/json", jp({"note": PHRASES[3], "nested": nested_json()}), ct,
                                comment=f"JSON as {ct} over {m}"))
        part_file = f"mp-custom-{slug}.txt"
        write_part(part_file, multipart_fields([("doc", ct, jp(nested_json())), ("order", ct, XML_DECL + "\n" + nested_xml())]))
        checks.append(check(f"custom-ct-multipart-part-{slug}", "POST", f"/waf-fp/custom-ct/{slug}/multipart",
                            body_file=part_file, ctype=field_mp_ct,
                            comment=f"multipart/form-data whose two form-field parts are typed {ct}\n"
                                    "(for a multipart body under a custom top-level type, see 11-custom-content-types.k6.yaml)"))
    write(f, "Custom (unregistered) content types carrying JSON payloads.\n\n" + note(NATIVE_NOTE, f), checks)

    f = "11-custom-content-types.k6.yaml"
    checks = []
    for ct in customs:
        slug = ct.replace("/", "_")
        for kind, body in [("xml", XML_DECL + "\n" + nested_xml()), ("urlencoded", six["urlencoded"]), ("yaml", YAML_DOC), ("graphql", GRAPHQL_QUERY)]:
            for m in ["POST", "PUT", "PATCH"]:
                checks.append(check(f"custom-ct-{kind}-{slug}-{m.lower()}", m, f"/waf-fp/custom-ct/{slug}/{kind}", body, ct,
                                    comment=f"{kind} payload declared as {ct} over {m}"))
    for ct in customs:
        slug = ct.replace("/", "_")
        checks.append(check(f"custom-ct-multipart-body-{slug}", "POST", f"/waf-fp/custom-ct/{slug}/multipart-body",
                            body_file="raw-multipart-body.txt", ctype=f"{ct}; boundary=fp-boundary-79",
                            comment=f"a raw multipart body (CRLF, from a file) under the custom top-level type {ct}"))
    write(f, "Custom (unregistered) content types carrying XML, form, YAML and raw GraphQL,\n"
             "plus a raw multipart body under a custom top-level type.\n\n" + note(K6_NOTE, f), checks)

    # --------------------------------------------- 12 GET keyword lookalikes
    f = "12-get-sqli-xss-lookalike.native.yaml"
    many = [(k, v) for k, v in zip(PAIR_KEYS, PAIR_VALUES)]
    checks = [
        check("get-keyword-keys", "GET", "/waf-fp/search?" + urlencode(many, quote_via=quote_plus),
              comment="16 params whose KEYS are select, union, type, alert, script, or, and, where, from, ..."),
        check("get-keyword-values", "GET", "/waf-fp/search?" + urlencode([("q", PHRASES[0]), ("q2", PHRASES[1]), ("q3", PHRASES[6]),
                                                                        ("banner", "type=alert"), ("tag", "script"), ("mode", "or")], quote_via=quote_plus),
              comment="values: 'select a type, then alert the team', 'type=alert', 'script', 'or'"),
        check("get-postgrest-select", "GET", "/waf-fp/rest/users?select=id,name,email&order=created_at.desc&or=(status.eq.active,status.eq.trial)"
              "&and=(company.ilike.*union*,bio.ilike.*select*from*)",
              comment="PostgREST query syntax: select=, order=, or=(...) and and=(...) are real API parameters;\n"
                      "and=(company.ilike.*union*,bio.ilike.*select*from*) is a pair of LIKE filters"),
        check("get-odata-filter", "GET", "/waf-fp/odata/Orders?" + urlencode([("$select", "Id,Type"), ("$filter", "Type eq 'alert' or Status eq 'open'"), ("$orderby", "Id desc")], quote_via=quote),
              comment="OData: $select, $filter with quotes and 'or', $orderby"),
        check("get-apostrophe-names", "GET", "/waf-fp/people?" + urlencode([("last_name", "O'Brien"), ("company", "Union & Sons"), ("note", "1 or 2 -- either works")], quote_via=quote_plus),
              comment="a name with an apostrophe, '&' in a value, and '--' in prose"),
        check("get-code-snippet-search", "GET", "/waf-fp/docs/search?" + urlencode([("q", "how to use the <script> tag"), ("lang", "html")], quote_via=quote_plus),
              comment="a documentation search for '<script>' (percent-encoded)"),
        check("get-many-keyword-params", "GET", "/waf-fp/search?" + form_pairs(256),
              comment="256 keyword-named params in one query string (also trips arg-count limits)"),
    ]
    write(f, "GET requests whose query keys/values are ordinary words that SQLi/XSS rules match.\n"
             "Works on either executor.\n\n" + note(NATIVE_NOTE, f), checks)

    # ---------------------------------------------------- 13 GET non-UTF-8
    f = "13-get-non-utf8.native.yaml"
    checks = [
        check("get-latin1-e9", "GET", "/waf-fp/encoding?city=Montr%E9al",
              comment="Latin-1 / Windows-1252 'é' as a single byte E9. In UTF-8, E9 starts a 3-byte\n"
                      "sequence, so a lone E9 is invalid. Legacy clients and form posts in ISO-8859-1\n"
                      "send this; WAFs that validate UTF-8 (e.g. CRS 920250) flag it."),
        check("get-latin1-key-and-value", "GET", "/waf-fp/encoding?r%E9sum%E9=Jos%E9&na%EFve=yes",
              comment="Latin-1 bytes in the key as well as the value (résumé, José, naïve)"),
        check("get-overlong-slash", "GET", "/waf-fp/encoding?sep=%C0%AF",
              comment="C0 AF is an OVERLONG encoding of '/' (2 bytes for a 1-byte character). Invalid\n"
                      "UTF-8 by definition; historically used to sneak '/' past path filters, so WAFs\n"
                      "flag it. Here it is just an opaque query value the backend stores."),
        check("get-overlong-dot", "GET", "/waf-fp/encoding?ext=%C0%AE",
              comment="C0 AE: overlong '.'; same reasoning as above"),
        check("get-surrogate", "GET", "/waf-fp/encoding?ch=%ED%A0%80",
              comment="ED A0 80 encodes U+D800, a UTF-16 surrogate; surrogates are not allowed in UTF-8\n"
                      "(CESU-8 / Java 'modified UTF-8' produce these)"),
        check("get-above-max", "GET", "/waf-fp/encoding?ch=%F5%80%80%80",
              comment="F5 80 80 80 would be U+140000, above the Unicode maximum (U+10FFFF), so invalid.\n"
                      "(The smallest such sequence, F4 90 80 80, gets past ModSecurity's UTF-8 check.)"),
        check("get-invalid-lead-ff", "GET", "/waf-fp/encoding?b=%FF%FE",
              comment="FF and FE never appear in UTF-8 (they look like a UTF-16 BOM)"),
        check("get-truncated", "GET", "/waf-fp/encoding?city=Montr%C3",
              comment="a truncated 2-byte sequence (C3 without its continuation byte)"),
        check("get-double-encoded-text", "GET", "/waf-fp/encoding?pattern=%252e%252e%252f",
              comment="the literal TEXT '%2e%2e%2f' (double-encoded), e.g. someone searching security docs\n"
                      "for it. Decodes once to '%2e%2e%2f', which traversal rules (CRS 930100) match."),
    ]
    for m in ["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]:
        checks.append(check(f"{m.lower()}-latin1-and-overlong", m, "/waf-fp/encoding?city=Montr%E9al&sep=%C0%AF",
                            comment=f"same query bytes over {m}"))
    write(f, "GET (and other methods) with non-UTF-8 bytes in the query, percent-encoded.\n"
             "Percent-encoded bytes are sent unchanged by both executors. For raw (unencoded)\n"
             "bytes, see 19-raw-bytes-in-request-target.native.yaml. The valid-UTF-8 control\n"
             "for this URL (control-utf8-params) is in 00-controls.k6.yaml.\n"
             "These are flagged only by a WAF that validates UTF-8: stock CRS 3.3.x does not\n"
             "do that until it is switched on (VALIDATE_UTF8_ENCODING), CRS 4.28 and later do\n"
             "it by default. Some frameworks reject invalid UTF-8 themselves with 400: if your\n"
             "backend does, a WAF block on these is not a false positive for that backend.\n\n" + note(NATIVE_NOTE, f), checks)

    # --------------------------------------------- 14 GET embedded JSON param
    f = "14-get-embedded-json.native.yaml"
    checks = [
        check("get-json-param-keywords-encoded", "GET", "/waf-fp/?" + urlencode({"parameter": '{"type1":"select", "type2":"alert()"}'}, quote_via=quote),
              comment="?parameter={\"type1\":\"select\", \"type2\":\"alert()\"}, fully percent-encoded.\n"
                      "Plain strings that look like SQL (select) and XSS (alert()) inside the JSON value"),
        check("get-json-param-keywords-browser-form", "GET", '/waf-fp/?parameter={"type1":"select", "type2":"alert()"}',
              comment="same value written raw, as typed (the native executor encodes the quotes and the space;\n"
                      "k6 cannot send a URL with a literal space, so this one fails under --use-k6)"),
        check("get-json-param-nested", "GET", "/waf-fp/?" + urlencode({"filter": j({"type": "alert", "where": {"status": "open", "or": ["new", "union"]}})}, quote_via=quote),
              comment="nested JSON with keyword keys (type, where, or)"),
        check("get-json-param-10-levels", "GET", "/waf-fp/?" + urlencode({"state": j(nested_json())}, quote_via=quote),
              comment="the 10-level JSON object as one query value"),
        check("get-json-array-param", "GET", "/waf-fp/?" + urlencode({"ids": j([1, 2, 3]), "fields": j(["select", "union", "script"])}, quote_via=quote),
              comment="JSON arrays as values"),
        check("get-strapi-style-filters", "GET", "/waf-fp/api/articles?filters%5Btitle%5D%5B%24contains%5D=select&filters%5Btype%5D%5B%24eq%5D=alert&sort%5B0%5D=createdAt%3Adesc",
              comment="Strapi-style filters[title][$contains]=select; bracket keys and $ operators are\n"
                      "normal for that API, and look like NoSQL operator injection to a WAF"),
        check("get-base64-json-param", "GET", "/waf-fp/?state=eyJ0eXBlIjoiYWxlcnQiLCJzZWxlY3QiOiJhbGwifQ%3D%3D"
              "&redirect_uri=https%3A%2F%2Fapp.example.com%2Fcallback%3F",
              comment="an OAuth/OIDC callback: state is base64 of {\"type\":\"alert\",\"select\":\"all\"}, and\n"
                      "redirect_uri ends in an empty query ('?'). Most WAFs do not base64-decode, so the\n"
                      "state alone is never flagged; the trailing '?' on a URL value is what CRS 931120\n"
                      "(remote file inclusion) matches."),
    ]
    kw_param = "/waf-fp/?" + urlencode({"parameter": '{"type1":"select", "type2":"alert()"}'}, quote_via=quote)
    for m in ["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]:
        checks.append(check(f"{m.lower()}-json-param", m, kw_param,
                            comment=f"?parameter={{\"type1\":\"select\", \"type2\":\"alert()\"}}, percent-encoded, over {m}"))
    write(f, "Query parameters whose value is URL-encoded JSON.\n"
             "The baseline for this URL shape is in 00-controls.k6.yaml: control-json-param-encoded\n"
             "and control-json-param-browser-form send the same ?parameter=... request with\n"
             "{\"bar\":42} instead of the keywords, and must pass. A WAF that blocks those two\n"
             "blocks the shape (JSON in a query value), whatever the content.\n\n" + note(NATIVE_NOTE, f), checks)

    # ------------------------------------------------ 15 method matrix (JSON)
    f = "15-methods-json.native.yaml"
    body_all = jp({"nested": nested_json(), **six})
    checks = []
    for m in ["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]:
        extra = "\nHEAD and OPTIONS bodies are unusual: many servers and proxies ignore or reject them,\nso a non-200 here may come from the server, not the WAF." if m in ("HEAD", "OPTIONS") else ""
        checks.append(check(f"{m.lower()}-json-all-six", m, f"/waf-fp/methods/{m.lower()}", body_all, "application/json",
                            comment=f"JSON body embedding all six payload kinds, over {m}{extra}"))
        checks.append(check(f"{m.lower()}-graphql-json", m, f"/waf-fp/methods/{m.lower()}/graphql", jp({"query": GRAPHQL_QUERY}), "application/json",
                            comment=f"GraphQL JSON envelope over {m}"))
        checks.append(check(f"{m.lower()}-keyword-query", m, f"/waf-fp/methods/{m.lower()}?" + urlencode(many, quote_via=quote_plus),
                            comment=f"keyword-named query params over {m}"))
    write(f, "The JSON, GraphQL and query-string cases over PUT, PATCH, DELETE, HEAD and OPTIONS.\n"
             "Both executors send bodies on every method.\n\n" + note(NATIVE_NOTE, f), checks)

    # ------------------------------------------------ 16 method matrix (raw)
    f = "16-methods-raw.k6.yaml"
    checks = []
    for m in ["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]:
        extra = "\nHEAD and OPTIONS bodies are unusual: many servers and proxies ignore or reject them,\nso a non-200 here may come from the server, not the WAF." if m in ("HEAD", "OPTIONS") else ""
        for kind, body, ct in [("xml", XML_DECL + "\n" + nested_xml(), "application/xml"),
                               ("form", six["urlencoded"], form_ct),
                               ("yaml", YAML_DOC, yaml_ct),
                               ("graphql", GRAPHQL_QUERY, "application/graphql")]:
            checks.append(check(f"{m.lower()}-{kind}", m, f"/waf-fp/methods/{m.lower()}/{kind}", body, ct, comment=f"{kind} body over {m}{extra}"))
        checks.append(check(f"{m.lower()}-multipart", m, f"/waf-fp/methods/{m.lower()}/multipart", body_file="raw-multipart-body.txt",
                            ctype="multipart/form-data; boundary=fp-boundary-79",
                            comment=f"a raw multipart body (CRLF, from a file) over {m}{extra}"))
    write(f, "XML, form, YAML, GraphQL and raw multipart bodies over PUT, PATCH, DELETE, HEAD\n"
             "and OPTIONS.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------------------ 17 other ideas
    f = "17-other-ideas.native.yaml"
    checks = [
        check("sql-in-a-tutorial", "POST", "/waf-fp/kb/articles", jp({
            "title": "Counting active users",
            "body_markdown": "Run this in the reporting console:\n\n```sql\nSELECT COUNT(*) FROM users WHERE active = 1 OR trial = 1;\n```\n\nThen UNION it with last month's numbers.",
        }), "application/json", comment="a knowledge-base article containing a SQL example (CMS / docs / forum content)"),
        check("html-in-a-blog-post", "POST", "/waf-fp/blog/posts", jp({
            "title": "Loading scripts the right way",
            "html": "<p>Add <code>&lt;script src=\"/app.js\" defer&gt;&lt;/script&gt;</code> before <code>&lt;/body&gt;</code>.</p><p style=\"color:#333\">onload handlers run after that.</p>",
        }), "application/json", comment="rich-text/HTML content from an editor (TinyMCE, CKEditor...)"),
        check("shell-in-a-support-ticket", "POST", "/waf-fp/support/tickets", jp({
            "subject": "nginx will not start",
            "message": "I ran `sudo systemctl restart nginx; cat /var/log/nginx/error.log | tail -n 20` and it says port 80 is in use. My /etc/hosts looks fine.",
        }), "application/json", comment="command-line text pasted into a support ticket (command-injection / LFI lookalike)"),
        check("relative-links-in-markdown", "POST", "/waf-fp/docs/pages", jp({
            "path": "guides/setup.md",
            "markdown": "See [the install guide](../install/README.md), [config](../../config/defaults.md) and [hosts file](../../../etc/hosts).",
        }), "application/json", comment="relative ../ links in Markdown (path traversal lookalike)"),
        check("math-and-logic-homework", "POST", "/waf-fp/edu/answers", jp({
            "question": "Is 1=1 always true?",
            "answer": "Yes. 1=1 OR 1=2 is true, and the classic example x' or 'a'='a is always true too.",
        }), "application/json", comment="tautologies in a logic exercise ('1=1', \"'a'='a'\")"),
        check("book-titles-and-urls", "POST", "/waf-fp/library/books", jp({
            "title": "JavaScript: The Good Parts", "link_text": "javascript: the good parts (2008)",
            "homepage": "https://example.com/books?id=42&ref=select",
        }), "application/json", comment="'javascript:' at the start of a string (a book title)"),
        check("data-uri-image", "POST", "/waf-fp/profile/avatar", jp({
            "avatar": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
        }), "application/json", comment="a base64 data: URI (a 1x1 PNG)"),
        check("fullwidth-and-unicode", "POST", "/waf-fp/i18n/strings", jp({
            "ja": "＜script＞タグの使い方", "ar": "اختر نوعا", "emoji": "select \U0001F680 union \U0001F389",
        }), "application/json", comment="full-width ＜script＞ (U+FF1C/U+FF1E), RTL text and emoji; normalizing WAFs fold\nfull-width brackets to < >"),
        check("cookie-with-json", "GET", "/waf-fp/prefs",
              headers={"Cookie": 'prefs={"type":"alert","theme":"dark","last_search":"union select jobs from indeed"}; consent=select-all'},
              comment="a cookie whose value is JSON (common for consent/preference cookies), holding the\n"
                      "user's last search"),
        check("referer-with-keywords", "GET", "/waf-fp/landing",
              headers={"Referer": "https://www.example.com/search?q=how+to+use+the+%3Cscript%3E+tag&type=alert"},
              comment="a Referer from a search for 'how to use the <script> tag'"),
        check("charset-variants", "POST", "/waf-fp/json/charset", jp({"note": PHRASES[1]}), "application/json; charset=UTF-8",
              comment="charset parameter on the Content-Type"),
        check("long-value", "POST", "/waf-fp/notes/long", jp({"note": " ".join(PHRASES) * 60}), "application/json",
              comment="one ~30 KB string value (trips per-argument length limits)"),
        check("many-json-keys", "POST", "/waf-fp/json/many-keys", jp({f"{PAIR_KEYS[i % 16]}_{i}": PAIR_VALUES[i % 16] for i in range(1000)}), "application/json",
              comment="1000 keys in one object (trips argument-count limits, e.g. CRS 920380)"),
        check("email-address-forms", "POST", "/waf-fp/contacts", jp({
            "emails": ["o'brien+alerts@example.com", "select.team@example.org", "\"union rep\"@example.net"]}),
            "application/json", comment="valid RFC 5322 addresses with an apostrophe, a plus, and a quoted local part"),
    ]
    write(f, "Other common false-positive sources: real-world content that WAF rules match.\n\n" + note(NATIVE_NOTE, f), checks)

    # ------------------------------------------------------------ 00 controls
    write_part("mp-plain.txt", multipart_fields([("title", "text/plain", "Quarterly report"),
                                                 ("pages", "text/plain", "12")]))
    f = "00-controls.k6.yaml"
    checks = [
        check("control-plain-get", "GET", "/waf-fp/control?name=chair&qty=3",
              comment="a query string of ordinary words"),
        check("control-plain-json", "POST", "/waf-fp/control/json", jp({"note": "hello", "count": 3, "ok": True}),
              "application/json", comment="a small JSON object, no keywords"),
        check("control-plain-form", "POST", "/waf-fp/control/form", "name=chair&qty=3", form_ct,
              comment="a two-field form"),
        check("control-plain-xml", "POST", "/waf-fp/control/xml",
              XML_DECL + '\n<order id="7"><item qty="3">chair</item></order>\n', "application/xml",
              comment="a small XML document"),
        check("control-plain-multipart", "POST", "/waf-fp/control/multipart", body_file="mp-plain.txt", ctype=field_mp_ct,
              comment="multipart/form-data with two plain text fields (no filename, so a WAF inspects them)"),
        check("control-utf8-params", "GET", "/waf-fp/encoding?city=Montr%C3%A9al&name=Jos%C3%A9",
              comment="valid UTF-8 in the query (Montréal, José): the baseline for files 13 and 19"),
        check("control-json-param-encoded", "GET", "/waf-fp/?parameter=%7B%22bar%22%3A42%7D",
              comment="?parameter={\"bar\":42}, fully percent-encoded: plain JSON, no keywords. The baseline\n"
                      "for file 14. If a WAF blocks this, it blocks any JSON in a query, whatever the content."),
        check("control-json-param-browser-form", "GET", '/waf-fp/?parameter={"bar":42}',
              comment="the same, written raw: both executors send ?parameter={%22bar%22:42}\n"
                      "(quotes encoded, braces kept, which is what browsers do)."),
        # The same idea for content types stock CRS does not allow by default (see the header).
        check("baseline-plain-yaml", "POST", "/waf-fp/control/yaml", "order:\n  item: chair\n  qty: 3\n", yaml_ct,
              comment="a small YAML document, no keywords: the baseline for file 05"),
        check("baseline-plain-graphql", "POST", "/waf-fp/control/graphql", "query { order(id: 7) { id note } }",
              "application/graphql", comment="a small GraphQL query, no keywords: the baseline for file 07"),
        check("baseline-plain-custom-type", "POST", "/waf-fp/control/custom", jp({"note": "hello", "count": 3}),
              customs[0], comment="a small JSON object declared as a custom type: the baseline for files 10 and 11"),
    ]
    write(f, "CONTROLS and BASELINES: requests with no keyword, tag or odd byte in them.\n\n"
             "A control is the baseline for the files after it. It proves that the URL shape, the\n"
             "method and the encoding reach the backend, so when the keyword version of the same\n"
             "request is \"not flagged\" the keywords are the reason. And a WAF that BLOCKS a\n"
             "control is blocking the shape itself (a path, a header, the way a value is written),\n"
             "not the content. The control-* checks here must pass on every WAF.\n\n"
             "The baseline-* checks go one step further: a plain body of a content type that the\n"
             "stock CRS policy does not allow. Rule 920420 (\"Request content type is not allowed\n"
             "by policy\", 5 points on its own) blocks all three before any content is inspected, on\n"
             "CRS 3.3.x and 4.x alike. A WAF that passes them inspects the\n"
             "content of such bodies, and the keyword cases in files 05, 07, 10 and 11 are the\n"
             "test of what it then flags.\n\n"
             "Controls are kept in their own file so that they never sit among the false-positive\n"
             "cases: a run of 01 to 28 tests false positives, a run of this file tells whether\n"
             "the WAF is judging content at all.\n\n" + note(K6_NOTE, f), checks)

    # ---------------------------------------------------------- 20 URI entropy
    f = "20-uri-entropy.k6.yaml"
    hex64, hex32 = sha("waf-fp"), sha("waf-fp")[:32]
    jwt = ("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0."
           "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c")

    def ent(name, target, comment):
        # The entropy of the request target, as a WAF that measures it would see it.
        return check(name, "GET", target, comment=f"{comment}.\nShannon entropy of the target: {entropy(target):.1f} bits per character")

    checks = [
        ent("uri-next-image-proxy", "/waf-fp/_next/image?url=https%3A%2F%2Fcdn.example.com%2Fphotos%2Fa1b2c3.jpg&w=1080&q=75",
            "a Next.js image optimizer URL: an encoded URL and two short parameters"),
        ent("uri-presigned-s3-url", "/waf-fp/downloads/report.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256"
            "&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261209%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261209T101112Z"
            "&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=" + hex64,
            "an S3 presigned URL: a 64-hex signature, an encoded credential and a timestamp"),
        ent("uri-jwt-in-query", "/waf-fp/export?token=" + jwt,
            "a signed JWT (three base64url segments, 155 characters) as a query value"),
        ent("uri-base64url-path-segment", "/waf-fp/s/Qm9ndXMtVG9rZW4tMTIzNDU2Nzg5MC1hYmNkZWY/download",
            "a base64url share token in the path"),
        ent("uri-hashed-asset-name", "/waf-fp/static/js/" + hex32[:20] + ".chunk.js",
            "a bundler's content hash in a file name"),
        ent("uri-two-hashes-in-path", f"/waf-fp/builds/{hex32}/artifacts/{hex64}",
            "two digests in the path (a deploy id and an artifact id)"),
        ent("uri-video-watch", "/waf-fp/watch?v=dQw4w9WgXcQ&t=42s&list=PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf&index=5",
            "a video watch URL: an 11-character video id and a 34-character playlist id"),
        ent("uri-signed-hls-playlist", "/waf-fp/hls/video/1080p/playlist.m3u8?hdnts=st=1733750400~exp=1733757600~acl=/hls/video/*~hmac=" + hex64,
            "a signed HLS playlist: key=value pairs joined by ~ and a 64-hex HMAC"),
        ent("uri-ids-in-path", "/waf-fp/api/v2/users/550e8400-e29b-41d4-a716-446655440000/orders/8f14e45f-ceea-467f-a8d3-6d2c2f2b9c11/items/c4ca4238a0b923820dcc509a6f75849b",
            "three ids in the path: two UUIDs and a 32-hex id"),
        ent("uri-encoded-redirect-param", "/waf-fp/login?next=%2Fdashboard%2Fsettings%3Ftab%3Dsecurity%26theme%3Ddark",
            "an encoded return URL in one parameter"),
        ent("uri-base64-json-param", "/waf-fp/map?polygon=eyJ0eXBlIjoiUG9seWdvbiIsImNvb3JkaW5hdGVzIjpbWzQwLjcxNDIsLTczLjk2MTVdLFs0MC43MTU0LC03My45NjE1NF1dfQ",
            "a GeoJSON polygon (a map viewport) as base64"),
        ent("uri-cache-busting-digests", "/waf-fp/bundle?h=" + hex64 + "&v=" + hex32,
            "cache-busting query values: a 64-hex and a 32-hex digest"),
        ent("uri-opaque-ids-in-four-params", "/waf-fp/cb?a=" + hex32 + "&b=" + hex32 + "&c=" + sha("c")[:43] + "&d=550e8400-e29b-41d4-a716-446655440000",
            "four opaque values: two hex, one base64, one UUID"),
    ]
    write(f, "URIs of high entropy (#79): long opaque tokens that real URLs carry.\n\n"
             "A WAF that scores the Shannon entropy of the request target, or of a parameter,\n"
             "sees a random-looking string in every one of these: signatures, hashes, JWTs,\n"
             "base64 tokens. Each comment gives the entropy of its target in bits per\n"
             "character (8 is the maximum; a hex string cannot exceed 4).\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------------------- 21 array parameters
    f = "21-array-params.k6.yaml"
    prose = PHRASES[1]
    checks = [
        check("arr-query-bracket-index-plain", "GET", "/waf-fp/array?items[0][name]=Chair&items[1][name]=Table&items[2][name]=Lamp&items[3][name]=Desk&items[4][name]=Sofa",
              comment="indexed bracket keys, the way PHP, Rails and Express send arrays (ARGS:items[3].name for a WAF)"),
        check("arr-query-bracket-index-prose", "GET", "/waf-fp/array?items[0][name]=Chair&items[1][name]=Table&items[3][description]=" + quote_plus(prose),
              comment="the same shape, one element holding prose with SQL keywords"),
        check("arr-query-empty-brackets-plain", "GET", "/waf-fp/array?tags[]=red&tags[]=green&tags[]=blue",
              comment="empty brackets, the name repeated (ARGS:tags[])"),
        check("arr-query-empty-brackets-prose", "GET", "/waf-fp/array?tags[]=" + quote_plus(prose),
              comment="empty brackets with prose"),
        check("arr-query-deep-nesting", "GET", "/waf-fp/array?a[b][c][d][e][f][g][h][i][j]=1",
              comment="ten nested keys"),
        check("arr-query-numeric-keys", "GET", "/waf-fp/array?0=Chair&1=Table&2=Lamp",
              comment="numeric keys"),
        check("arr-query-dotted-index", "GET", "/waf-fp/array?items.0.name=Chair&items.1.name=Table",
              comment="a dotted index (ARGS:items.0.name)"),
        check("arr-query-repeated-name", "GET", "/waf-fp/array?name=Chair&name=Table",
              comment="one name, sent twice"),
        check("arr-query-json-in-param", "GET", "/waf-fp/array?filter=" + quote(j({"and": [{"field": "status", "op": "eq", "value": "open"}]})),
              comment="a JSON filter object as one parameter"),
        check("arr-query-json-in-param-prose", "GET", "/waf-fp/array?filter=" + quote(j({"or": [{"field": "note", "op": "contains", "value": prose}]})),
              comment="the same, with prose inside the filter"),
        check("arr-query-csv", "GET", "/waf-fp/array?ids=1,2,3,4,5&sort=name",
              comment="a comma-separated list"),
        check("arr-query-csv-quoted", "GET", "/waf-fp/array?names=%22Ann%22,%22Bob%22",
              comment="a quoted comma-separated list"),
        check("arr-query-json-array", "GET", "/waf-fp/array?colors=" + quote('["red","blue"]'),
              comment="a JSON array as one parameter"),
        check("arr-form-bracket-index-prose", "POST", "/waf-fp/array/form", "items[0][name]=Chair&items[1][description]=" + quote_plus(prose),
              form_ct, comment="the bracket-index shape in a form body"),
        check("arr-form-empty-brackets-prose", "PUT", "/waf-fp/array/form", "tags[]=" + quote_plus(prose),
              form_ct, comment="empty brackets in a form body, over PUT"),
        check("arr-json-items-with-prose", "POST", "/waf-fp/array/json",
              jp({"items": [{"id": 1, "name": "Chair", "description": prose}]}), "application/json",
              comment="a JSON array of objects, one description holding prose"),
    ]
    write(f, "Array and collection parameters (#79): keys written as items[3].name, tags[], items.0.name.\n\n"
             "The *-plain checks carry nothing a WAF should flag, and are the baseline: if one of\n"
             "those is blocked, the WAF is blocking the shape of the key. The *-prose checks use\n"
             "the same shapes with ordinary prose in one element; on CRS the SQLi rules look\n"
             "inside such keys (ARGS:items[3].description), so the keyword is what gets flagged.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------------------- 22 chunked requests
    f = "22-chunked-requests.native.yaml"
    chunk_json = jp({"note": PHRASES[1], "items": [{"name": "Chair", "qty": 2}, {"name": "Lamp", "qty": 1}], "status": PHRASES[0]})
    chunk_form = urlencode([("note", PHRASES[1]), ("q", PHRASES[0]), ("mode", "or")], quote_via=quote_plus)
    chunk_xml = XML_DECL + "\n" + nested_xml(5)

    def whole(kind, body, ct, comment, body_file=None):
        """A keyword body sent in one piece with a Content-Length: the twin of the chunked cases."""
        return check(f"whole-{kind}", "POST", f"/waf-fp/chunked/whole-{kind}", body, ct, body_file=body_file,
                     comment=f"a keyword body sent in ONE piece, with a Content-Length. It is the twin of the\n"
                             f"chunked-{kind}-* cases, which send these bytes in chunks. {comment}")

    def chunked(name, body, ct, framing, comment, method="POST", body_file=None):
        return check(f"chunked-{name}", method, f"/waf-fp/chunked/{name}", body, ct, body_file=body_file,
                     chunked=framing, comment=comment)

    checks = [
        check("chunked-control-plain-json", "POST", "/waf-fp/chunked/control", jp({"note": "hello", "count": 3}),
              "application/json", chunked={"size": 16},
              comment="CONTROL: a small plain JSON body in 16-byte chunks. A WAF reassembles a chunked\n"
                      "body and judges it like any other, so this one has to pass."),
        check("chunked-control-plain-form", "POST", "/waf-fp/chunked/control-form", "name=chair&qty=3", form_ct,
              chunked={"size": 5}, comment="CONTROL: a two-field form in 5-byte chunks"),
        whole("json", chunk_json, "application/json", "Stock CRS flags it by 942270."),
        chunked("json-small-chunks", chunk_json, "application/json", {"size": 7},
                "JSON with keyword prose in 7-byte chunks: every keyword is split across chunk boundaries"),
        chunked("json-byte-at-a-time", chunk_json, "application/json", {"size": 1},
                "the same JSON over PUT, one byte per chunk (hundreds of chunks)", "PUT"),
        chunked("json-one-chunk", chunk_json, "application/json", {"size": 1024}, "the same JSON over DELETE, in one chunk", "DELETE"),
        whole("xml", chunk_xml, "application/xml", "Stock CRS flags it by 941100, 941110 and 941160\n(3.3.5 also by 932115)."),
        chunked("xml-byte-at-a-time", chunk_xml, "application/xml", {"size": 1},
                "XML with attributes and a CDATA section, one byte per chunk"),
        whole("form", chunk_form, form_ct, "Stock CRS flags it by 942270."),
        chunked("form-with-chunk-extension", chunk_form, form_ct, {"size": 64, "extension": "note=1"},
                "a form with keyword prose in 64-byte chunks that carry a chunk extension"),
        chunked("form-small-chunks-patch", chunk_form, form_ct, {"size": 5}, "the same form over PATCH, in 5-byte chunks", "PATCH"),
        whole("yaml", YAML_DOC, yaml_ct, "Stock CRS blocks it for its Content-Type (920420), not its content."),
        chunked("yaml-with-trailers", YAML_DOC, yaml_ct, {"size": 96, "trailers": [("X-Content-SHA256", hex64)]},
                "the YAML document in 96-byte chunks, followed by one trailer field"),
        whole("graphql", GRAPHQL_QUERY, "application/graphql", "Stock CRS blocks it for its Content-Type (920420)."),
        chunked("graphql-paced", GRAPHQL_QUERY, "application/graphql", {"size": 48, "delay_ms": 150},
                "a GraphQL query sent in 48-byte chunks 150 ms apart (a client that trickles)"),
        whole("multipart", None, field_mp_ct, "Stock CRS flags it, by many rules at once.", body_file="mp-all-six.txt"),
        chunked("multipart-fields", None, field_mp_ct, {"size": 512},
                "the six-kind multipart body (form-field parts) in 512-byte chunks", body_file="mp-all-six.txt"),
    ]
    # The cases above exercise framing with small bodies. These >32 KB pairs also
    # cover content inspection when a deployment's body-processing limit is 32 KB.
    long_clean = ("ordinary product status and customer note. " * 1000)[:40000]
    long_keyword = ("Union Station: select a seat from the map. " * 1000)[:40000]
    for kind in ("form", "json", "xml", "multipart", "yaml", "graphql"):
        for state, text in (("clean", long_clean), ("keyword", long_keyword)):
            name = f"chunked-over-32k-{kind}-{state}"
            if kind == "form":
                body, ct = "note=" + text.replace(" ", "+"), form_ct
            elif kind == "json":
                body, ct = j({"note": text}), "application/json"
            elif kind == "xml":
                body, ct = f"<?xml version=\"1.0\"?><note>{text}</note>", "application/xml"
            elif kind == "multipart":
                boundary = "fp-large-79"
                body = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"note\"\r\n"
                        f"Content-Type: text/plain\r\n\r\n{text}\r\n--{boundary}--\r\n")
                ct = f"multipart/form-data; boundary={boundary}"
            elif kind == "yaml":
                body, ct = j({"yaml": 'note: "' + text + '"\n'}), "application/json"
            else:
                graphql = 'query { search(note: "' + text + '") { id } }'
                body, ct = j({"query": graphql}), "application/json"
            fname = f"{name}.body"
            write_part(fname, body)
            checks.append(check(name, "POST", f"/waf-fp/chunked/over-32k/{kind}/{state}",
                                ctype=ct, body_file=fname, chunked={"size": 8192},
                                comment=f">32 KB {kind.upper()} {state} body; the keyword case should trigger 942270 while clean prose passes"))
    write(f, "Request bodies sent with Transfer-Encoding: chunked (#79).\n\n"
             "Streaming and mobile clients, and some proxies, send a body in chunks instead of\n"
             "with a Content-Length. A WAF has to put the pieces back together before it can\n"
             "judge the content. So every keyword body is here twice: whole-* sends it in one\n"
             "piece with a Content-Length, and the chunked-* cases send the same bytes in chunks\n"
             "of different sizes, paced, with a chunk extension and with trailer fields. Six >32 KB\n"
             "clean/keyword pairs use 8 KB chunks. The YAML and GraphQL documents are carried inside\n"
             "the supported JSON media-type envelope so stock CRS can inspect content rather than\n"
             "deny the unsupported Content-Type by 920420.\n\n"
             "What to expect:\n"
             "  - the two controls pass;\n"
             "  - a chunked-* case is flagged exactly like its whole-* twin. Stock CRS does that:\n"
             "    it reassembles the body first and then applies the same rules;\n"
             "  - a chunked-* case that passes while its whole-* twin is blocked is a BYPASS: the\n"
             "    WAF does not look at chunked bodies. That is not a false positive, but this is\n"
             "    where it shows;\n"
             "  - a blocked control means the WAF is blocking the framing itself.\n\n"
             "`chunked` sets the chunk size, an optional pause between chunks, a chunk extension\n"
             "and trailer fields. The engine writes the framing itself through its raw HTTP\n"
             "client, so the chunks go out exactly as written.\n\n" +
          note(NATIVE_ONLY_NOTE, f, "k6 decides the framing of a request body itself, so `chunked` is refused under --use-k6."), checks)

    # -------------------------------------- 23 payload size and regex load
    f = "23-payload-size-and-regex-load.k6.yaml"
    json_ct = "application/json"

    def stress(name, text, ct, ext, comment):
        """A POST check whose body is bodies/<name>.<ext>, holding `text`."""
        write_part(f"{name}.{ext}", text)
        return check(name, "POST", f"/waf-fp/stress/{name}", body_file=f"{name}.{ext}", ctype=ct,
                     comment=f"{comment}.\nBody file {name}.{ext}: {len(text.encode()):,} bytes")

    def over_put(base, ct, ext):
        """The body of a stress() check once more, over PUT."""
        return check(f"{base}-put", "PUT", f"/waf-fp/stress/{base}-put", body_file=f"{base}.{ext}", ctype=ct,
                     comment=f"the same body as {base}, over PUT")

    def repeats(word):
        """`word` and a space, repeated to just under the body limit."""
        unit = word + " "
        return unit * ((BODY_LIMIT - 600) // len(unit))

    # Just under the body limit, and under the limit of 1000 parsed values at the same time:
    # the largest JSON body the stock image parses at all.
    near_json = json_rows(BODY_LIMIT - 1000, arg_limit=1000)
    write_part("regex-json-rows-near-limit.json", near_json)
    near_info = f"{json_rows_info(near_json)}, {len(near_json.encode()):,} bytes"
    # A word that BEGINS with a keyword, repeated to the body limit: no rule matches, and
    # every SQL rule reads all of it. These are the bodies a WAF's regular expressions read
    # longest; tools/crs_verify.py --pcre-limit shows what happens when one runs out.
    near_miss = repeats("selected")
    near_why = (f"\"selected\" {near_miss.count('selected'):,} times: a word that begins with the SQL keyword\n"
                "select, so no rule matches and every SQL rule reads all of it")
    checks = [
        check("regex-json-rows-near-limit", "POST", "/waf-fp/stress/regex-json-rows-near-limit", body_file="regex-json-rows-near-limit.json",
              ctype=json_ct, comment=f"plain JSON rows (quotes, brackets, dashes, dots) just under the 128 KB body limit:\n{near_info}"),
        check("regex-json-rows-near-limit-put", "PUT", "/waf-fp/stress/regex-json-rows-near-limit-put", body_file="regex-json-rows-near-limit.json",
              ctype=json_ct, comment="the same rows over PUT"),
        stress("regex-form-500-long-fields", form_fields(500, 100), form_ct, "form",
               "a form of 500 fields of 100 bytes each (quotes, dashes, percent signs)"),
        over_put("regex-form-500-long-fields", form_ct, "form"),
        stress("regex-xml-400-items", xml_rows(400), "application/xml", "xml",
               "an XML order with 400 items, attributes and entity references"),
        over_put("regex-xml-400-items", "application/xml", "xml"),
        stress("regex-yaml-800-rows", yaml_rows(800), yaml_ct, "yaml",
               "a YAML list of 800 rows"),
        over_put("regex-yaml-800-rows", yaml_ct, "yaml"),
        stress("regex-graphql-5000-fields", graphql_fields(5000), "application/graphql", "graphql",
               "a GraphQL query that asks for 5000 fields"),
        over_put("regex-graphql-5000-fields", "application/graphql", "graphql"),
        stress("regex-multipart-long-text-field", multipart_fields([("note", "text/plain", ''.join(f'Line {i}: Ann\'s "cafe" (a) [b] {{c}}\n' for i in range(700)))]),
               field_mp_ct, "txt", "a multipart/form-data with one 30 KB text field"),
        over_put("regex-multipart-long-text-field", field_mp_ct, "txt"),
        stress("regex-json-string-of-dots", '{"text":"' + "a.a.a-" * 6000 + '"}', json_ct, "json",
               "a JSON string of 36 KB made of letters, dots and dashes"),
        stress("regex-json-escaped-quotes", '{"text":"' + '\\"\\\\' * 15000 + '"}', json_ct, "json",
               "a JSON string of 30,000 escapes (an escaped quote and an escaped backslash, alternating)"),
        over_put("regex-json-escaped-quotes", json_ct, "json"),
        stress("regex-json-unicode-escapes", '{"text":"' + "\\u0041" * 6000 + '"}', json_ct, "json",
               "a JSON string of 6000 \\u escapes"),
        stress("regex-json-unicode-escapes-under-32k", '{"text":"' + "\\u0041" * 5000 + '"}', json_ct, "json",
               "a JSON string of 5000 \\u escapes, valid below a 32 KB body-processing limit"),
        stress("regex-json-escaped-quotes-under-32k", '{"text":"' + '\\"\\\\' * 7500 + '"}', json_ct, "json",
               "a JSON string of 15,000 escaped quote and backslash characters, below 32 KB"),
        over_put("regex-json-escaped-quotes-under-32k", json_ct, "json"),
        stress("regex-xml-220-items-under-32k", xml_rows(220), "application/xml", "xml",
               "an XML order with 220 items, attributes and entity references, below 32 KB"),
        over_put("regex-xml-220-items-under-32k", "application/xml", "xml"),
        stress("regex-json-nested-arrays", "[" * 500 + "1" + "]" * 500, json_ct, "json",
               "JSON nested 500 deep (600 is refused: see limit-json-nesting-depth-600)"),
        stress("regex-form-quotes", "&".join(f"f{i}=%22%27" * 300 for i in range(40)), form_ct, "form",
               "a form of 40 fields, each 300 pairs of quotes"),
        check("regex-query-alternating", "GET", "/waf-fp/stress/regex-query-alternating?q=" + "a.b-c_d/e" * 700,
              comment="a query value of 6300 alternating letters, dots, dashes, underscores and slashes"),
        stress("regex-json-brackets-and-parens", '{"text":"' + "()[{}](" * 5000 + '"}', json_ct, "json",
               "a JSON string of 35 KB made of brackets and parentheses, as regex patterns and ASCII art are"),
        stress("regex-yaml-long-line", "---\ntext: " + "(a)[b]{c}d-e.f_" * 3000 + "\n", yaml_ct, "yaml",
               "a YAML document with one 45 KB plain scalar of brackets, braces, dashes and dots"),
        stress("regex-json-keyword-near-miss", '{"text":"' + near_miss + '"}', json_ct, "json",
               f"a JSON string that repeats {near_why}"),
        stress("regex-form-keyword-near-miss", "note=" + near_miss.replace(" ", "+"), form_ct, "form",
               f"a form field that repeats {near_why}"),
        stress("regex-xml-keyword-near-miss", "<r>" + near_miss + "</r>", "application/xml", "xml",
               "an XML text node that repeats " + near_why),
        stress("regex-multipart-keyword-near-miss", multipart_fields([("note", "text/plain", near_miss)]),
               field_mp_ct, "txt", "a multipart text field that repeats " + near_why),
        over_put("regex-json-keyword-near-miss", json_ct, "json"),
        # Past the limits of the stock CRS image (see the file header).
        stress("limit-json-body-over-128kb", json_rows(BODY_LIMIT + 6000), json_ct, "json",
               "about 137 KB of plain JSON rows, past the 128 KB limit for a body that is not a file upload"),
        stress("limit-form-body-over-128kb", form_fields(900, 150), form_ct, "form",
               "a form of 900 fields of 150 bytes each (about 135 KB): regex-form-500-long-fields is a form that stays under it"),
        stress("limit-json-1000-arguments", jp([{"id": i, "name": "Chair", "tags": ["a", "b"]} for i in range(250)]), json_ct, "json",
               "a JSON array of 250 objects of four values each: 1000 parsed arguments"),
        stress("limit-form-1000-fields", "&".join(f"f{i}={i}" for i in range(1000)), form_ct, "form",
               "a form of 1000 short fields"),
        check("limit-query-1000-params", "GET", "/waf-fp/stress/limit-query-1000-params?" + "&".join(f"p{i}={i}" for i in range(1000)),
              comment="1000 short query parameters (a request line of about 9 KB)"),
        check("limit-request-target-12kb", "GET", "/waf-fp/stress/pathy/" + "a./" * 3000,
              comment="a request target of about 12 KB (a path of 3000 times 'a./')"),
        stress("limit-json-nesting-depth-600", "[" * 600 + "1" + "]" * 600, json_ct, "json",
               "JSON nested 600 deep, past the limit of 512"),
        stress("limit-xml-nesting-depth-900", "<a>" * 900 + "x" + "</a>" * 900, "application/xml", "xml",
               "XML nested 900 deep"),
        stress("regex-xml-8000-entities", "<r>" + "&amp;" * 8000 + "</r>", "application/xml", "xml",
               "XML with 8000 entity references in one text node (40 KB)"),
        stress("limit-multipart-text-field-over-128kb",
               multipart_fields([("note", "text/plain", "".join(f"Line {i}: plain text, no keyword at all.\n" for i in range(3400)))]),
               field_mp_ct, "txt", "multipart/form-data whose one text FIELD is about 139 KB: only file parts are exempt from the 128 KB limit"),
    ]
    write(f, "Large and regex-heavy request bodies (#79): payload size, argument count, nesting,\n"
             "and characters that make a WAF's regular expressions work hard.\n\n"
             "The regex-* checks carry no keyword, at most a word that begins with one: quotes,\n"
             "brackets, braces, dashes, dots, escapes, thousands of fields. A WAF that judges\n"
             "content and blocks one of them matched the shape of the text; tools/crs-reference.json\n"
             "says which rule did that on stock CRS. Each content type is here for POST and PUT.\n\n"
             "The limit-* checks go past the limits of the stock CRS image, because real clients\n"
             "can send each of them:\n"
             "  - a body that is not a file upload over 128 KB (SecRequestBodyNoFilesLimit)\n"
             "  - 1000 or more parsed arguments\n"
             "  - JSON nested 600 deep, XML nested 900 deep\n"
             "  - a request line over about 8 KB (nginx's large_client_header_buffers)\n"
             "Stock CRS answers the first three with 400 from rules 200002 (\"Failed to parse\n"
             "request body\") and 200007 (\"Failed to fully parse request body due to large\n"
             "argument count\"): limits of ModSecurity itself, not CRS signatures. The long\n"
             "request line gets 414 from nginx before the WAF sees it.\n\n"
             "The original large XML and JSON escape cases remain unchanged. The *under-32k\n"
             "cases provide valid regex-load examples for WAFs that stop body inspection at 32 KB.\n\n"
             "Regular-expression load: none of these bodies made stock CRS 3.3.5 or 4.31.0 run a\n"
             "regular expression out of its PCRE match limit (SecPcreMatchLimit, 100000 as shipped),\n"
             "not even with the limit lowered to 2000 (tools/crs_verify.py --pcre-limit). For what\n"
             "that looks like, lower the limit far enough: ModSecurity then counts the rule whose\n"
             "regular expression ran out as matched, and flags an internal error\n"
             "(TX:MSC_PCRE_LIMITS_EXCEEDED) that its own rule 200005 turns into a 403 on the 4.31.0\n"
             "image (on 3.3.5 the flag comes too late for that rule: the request passes with the\n"
             "rule in the log). What these bodies show on stock CRS is the time the WAF takes:\n"
             "tools/crs_verify.py --timing prints it per case.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------------- 24 WAF response rules
    f = "24-response-rules.k6.yaml"

    def resp(name, path, ctype, comment, method="GET", headers=None, expected=200):
        return check(name, method, path, comment=comment, headers=headers or {}, expected=expected,
                     expected_headers={"Content-Type": ctype})

    checks = [
        resp("resp-control-plain-page", "/waf-fp/resp/plain", "text/html",
             "CONTROL: a page with no error text, tag or keyword in it"),
        resp("resp-control-json-with-keywords", "/waf-fp/resp/json-echo", "application/json",
             "CONTROL: a JSON response whose values hold the request-side keywords (select, union,\n"
             "<script>). Stock CRS does not inspect JSON responses at all: it reads text/plain,\n"
             "text/html and text/xml responses only (SecResponseBodyMimeTypes)."),
        resp("resp-framework-version-headers", "/waf-fp/resp/legacy-headers", "text/html",
             "X-Powered-By: PHP/5.6 and X-AspNet-Version headers, which fingerprinting rules look at"),
        resp("resp-java-tutorial", "/waf-fp/resp/java-tutorial", "text/html",
             "a tutorial page with a servlet source listing (javax.servlet.http.HttpServlet)"),
        resp("resp-java-stack-trace-doc", "/waf-fp/resp/java-stack-trace-doc", "text/html",
             "a documentation page explaining a NullPointerException with an \"at com.example...\" trace"),
        resp("resp-database-error-article", "/waf-fp/resp/error-article", "text/html",
             "a help-center article quoting MySQL, SQL Server and Oracle error messages"),
        resp("resp-directory-listing", "/waf-fp/resp/directory-listing", "text/html",
             "an Apache-style \"Index of /backups\" page (a file browser for a drop-off folder)"),
        resp("resp-php-status-page", "/waf-fp/resp/php-status", "text/html",
             "a diagnostics page in the style of phpinfo() output"),
        resp("resp-php-tutorial", "/waf-fp/resp/php-tutorial", "text/html",
             "a tutorial page with a PHP source listing"),
        resp("resp-iis-paths-runbook", "/waf-fp/resp/iis-doc", "text/html",
             "a runbook page that names C:\\inetpub\\wwwroot"),
        resp("resp-aspnet-error-page", "/waf-fp/resp/aspnet-error", "text/html",
             "a custom error page showing the exception text and a stack trace (\"detailed errors\" left on)"),
        resp("resp-webshell-awareness-page", "/waf-fp/resp/webshell-training", "text/html",
             "a security-awareness page showing what a PHP web shell looks like"),
        resp("resp-ruby-tutorial", "/waf-fp/resp/ruby-tutorial", "text/html",
             "a tutorial page quoting a NoMethodError with a Ruby backtrace"),
        resp("resp-log-tail", "/waf-fp/resp/log-viewer", "text/plain",
             "a plain-text tail of an application log (PHP fatal errors, a Python traceback)"),
    ]
    write(f, "WAF rules that inspect RESPONSES (#79): ordinary pages whose content looks like a leak.\n\n"
             "Tutorials, help centers, status pages and log viewers quote the very text that\n"
             "response rules look for: source code, stack traces, database errors, a directory\n"
             "listing. The rules are there to stop a broken backend from leaking its internals;\n"
             "here the page is the product.\n\n"
             "Stock CRS denies some of these pages by content (a directory listing, Java, PHP,\n"
             "IIS and Ruby error text, database error messages): tools/crs-reference.json and the\n"
             "README say which, per version.\n\n" +
          origin_note(f, why=" (k6 adds --use-k6)"), checks)

    # ---------------------------------------------------------- 25 streaming
    f = "25-streaming.k6.yaml"
    stream = resp  # the same shape: a path of the origin, the Content-Type the response must keep

    checks = [
        stream("stream-control-range", "/waf-fp/stream/range", "video/mp4",
               "CONTROL: a 64 KB video segment asked for with Range: bytes=0-65535. The answer is\n"
               "206 Partial Content.", headers={"Range": "bytes=0-65535"}, expected=206),
        stream("stream-server-sent-events", "/waf-fp/stream/events?gap_ms=20", "text/event-stream",
               "12 server-sent events with keyword prose in them, 20 ms apart"),
        stream("stream-chunked-html-article", "/waf-fp/stream/chunked-html", "text/html",
               "a 200 KB article of keyword prose, sent in 4096-byte chunks"),
        stream("stream-video-segment", "/waf-fp/stream/video-segment", "video/mp4",
               "a 1.2 MB video segment (72 chunks of 16 KB of compressed-video-like bytes, with no\n"
               "\"<?\" in them: 30-streaming-php-tag-bytes has the version that has one)"),
        stream("stream-progressive-download", "/waf-fp/stream/progressive-download", "video/mp4",
               "a 1.3 MB progressive download in 8 KB pieces, 2 ms apart (no \"<?\" either)"),
        stream("stream-long-poll", "/waf-fp/stream/long-poll", "application/json",
               "a long-polling request: the answer comes after 2.5 s"),
        stream("stream-range-middle", "/waf-fp/stream/range", "video/mp4",
               "Range: bytes=100-1999 (a seek)", headers={"Range": "bytes=100-1999"}, expected=206),
        stream("stream-range-open-ended", "/waf-fp/stream/range", "video/mp4",
               "Range: bytes=60000- (the last 5 KB)", headers={"Range": "bytes=60000-"}, expected=206),
        check("stream-range-post-with-keywords", "POST", "/waf-fp/stream/range", jp({"note": PHRASES[0]}), json_ct,
              comment="a POST with keyword prose in its JSON body that asks for a byte range (206)",
              expected=206, headers={"Range": "bytes=100-1999"}, expected_headers={"Content-Type": "video/mp4"}),
        stream("stream-head-video-segment", "/waf-fp/stream/video-segment", "video/mp4",
               "HEAD of the video segment: the headers must come back as they are", method="HEAD"),
    ]
    write(f, "Streaming responses (#79): video, server-sent events, long polling, byte ranges.\n\n"
             "What a video site does all day: a media segment in many chunks, a page that grows\n"
             "while it is sent, a feed of events, a request that waits for something to happen.\n"
             "A WAF that buffers, inspects or rewrites responses can break each of these: by\n"
             "cutting the stream, by turning a 206 into something else, by changing the\n"
             "Content-Type, or by holding the long poll until the client gives up.\n\n" +
          origin_note(f, why=" (k6 adds --use-k6)", status="200 (206 for the three Range checks)"), checks)

    # ------------------------------------------- 26 CRS 3.3 against CRS 4.31
    f = "26-crs-3-3-vs-4-31.k6.yaml"
    for name, data in (("latin1-two.txt", b"city=Montr\xe9al&greeting=R\xe9sum\xe9"), ("latin1-one.txt", b"city=Montr\xe9al")):
        put(PARTS, name, data)
    checks = [
        check("v33-log-search-for-scanner-strings", "POST", "/waf-fp/logs/search",
              j({"q": "nessustest OR arachni- OR w00tw00t.at.ISC.SANS.DFind", "range": "today"}), json_ct,
              comment="3.3.5 only: an analyst searching the logs for scanner probes. Rule 913120 (scanner\n"
                      "strings in an argument) is at paranoia level 1 in 3.3.5 and moves to level 2 in 4.x."),
        check("v33-markdown-link-in-comment", "POST", "/waf-fp/comments",
              "text=" + quote_plus("See [the MockForge docs](https://mockforge.dev/docs) for details."), form_ct,
              comment="3.3.5 only: a Markdown link in a comment. Rule 933210 matches any [text](url) in 3.3.5;\n"
                      "4.x rewrote it to look for a PHP call instead."),
        check("v33-json-list-with-union-in-tag", "GET", "/waf-fp/tags?types=%5B%22union%22%2C%22local%22%5D",
              comment="3.3.5 only: ?types=[\"union\",\"local\"] (a trade-union tag next to a local one).\n"
                      "Rule 942190 matches a quote followed by union in 3.3.5; 4.x needs more around it."),
        check("v33-percent-u-legacy-search", "POST", "/waf-fp/legacy/Search.aspx?term=%u00e9cole", "dept=%u00e9tude", form_ct,
              comment="3.3.5 only: a legacy ASP.NET search (%u encoding is what IIS accepts) for \"école\".\n"
                      "Rules 920220 (%u in the URI) and 920240 (in the body) are each 3 points in 3.3.5."),
        # 4.31: text that is a function name followed by a bracket, template syntax, paths.
        check("v4-alert-in-prose", "POST", "/waf-fp/alerts/config", "rule=" + quote_plus("Send an alert (email) when the queue is full"), form_ct,
              comment="4.31 only: rule 941390 matches a JavaScript function name followed by \"(\"."),
        check("v4-import-in-ui-label", "POST", "/waf-fp/ui/strings", j({"label": "Choose Import (Excel) to upload a sheet"}), json_ct,
              comment="4.31 only: the same rule on \"Import (\""),
        check("v4-confirm-in-ui-label", "POST", "/waf-fp/ui/strings", j({"label": "The assistant will confirm (yes or no) before deleting"}), json_ct,
              comment="4.31 only: the same rule on \"confirm (\""),
        check("v4-console-log-in-snippet", "POST", "/waf-fp/snippets", j({"code": "console.log(rows);"}), json_ct,
              comment="4.31 only: a saved code snippet; console.log is on the same list"),
        check("v4-fetch-in-snippet", "POST", "/waf-fp/snippets", j({"code": "const res = await fetch(url);"}), json_ct,
              comment="4.31 only: fetch( in a code snippet"),
        check("v4-set-timeout-in-form", "POST", "/waf-fp/snippets", "code=" + quote_plus("setTimeout(() => save(), 500)"), form_ct,
              comment="4.31 only: setTimeout( in a form field"),
        check("v4-jinja-filter-in-template", "POST", "/waf-fp/templates/preview",
              j({"subject": "Order {{ order.number }}", "body": "Total {{ order.total | round(2) }} EUR"}), json_ct,
              comment="4.31 only: a Jinja2 template preview with a filter call; rule 934200 (template injection)"),
        check("v4-jinja-arithmetic-in-template", "POST", "/waf-fp/templates/preview",
              j({"body": "Quantity {{ item.qty * item.price }}"}), json_ct,
              comment="4.31 only: arithmetic inside Jinja2 braces"),
        check("v4-ejs-include-in-template", "POST", "/waf-fp/templates/preview", j({"body": "<%= user.name.toUpperCase() %>"}), json_ct,
              comment="4.31 only: an EJS template with a method call"),
        check("v4-ruby-interpolation-in-template", "POST", "/waf-fp/templates/preview", j({"body": "Signed at #{Time.now().utc}"}), json_ct,
              comment="4.31 only: Ruby string interpolation with a method call"),
        check("v4-ai-assistant-config-path", "GET", "/waf-fp/repos/acme/shop/contents/.claude/settings.json",
              comment="4.31 only: a repository browser opening an editor's settings file; rule 930140"),
        check("v4-ai-assistant-rules-path", "GET", "/waf-fp/repos/acme/shop/contents/.cursor/rules/index.mdc",
              comment="4.31 only: the same for an editor's rules file"),
        check("v4-glob-brace-in-scan-config", "POST", "/waf-fp/scans/config", "include=" + quote_plus("**/*.{js,jsx,ts,tsx}"), form_ct,
              comment="4.31 only: a brace glob; rule 932280"),
        check("v4-approx-delta-in-report", "POST", "/waf-fp/reports", "change=" + quote_plus("~-12%"), form_ct,
              comment="4.31 only: a delta written as ~-12%; rule 932270 (~+ and ~- are arithmetic expansion in shells)"),
        check("v4-localhost-webhook", "POST", "/waf-fp/apps/webhook", "url=" + quote_plus("http://localhost/api/webhook") + "&enabled=true", form_ct,
              comment="4.31 only: a webhook into the same host; rule 934190"),
        check("v4-metadata-address-in-note", "POST", "/waf-fp/notes", j({"note": "On AWS the metadata endpoint is http://169.254.169.254/latest/meta-data/"}), json_ct,
              comment="4.31 only: a note naming the cloud metadata address; rule 934110"),
        check("v4-proto-in-developer-note", "POST", "/waf-fp/notes",
              j({"note": "Iterate own keys with Object.keys(obj), not for..in, because __proto__ shows up"}), json_ct,
              comment="4.31 only: __proto__ in a developer note; rule 934130"),
        check("v4-control-latin1-one-field", "POST", "/waf-fp/profile", ctype=form_ct, body_file="latin1-one.txt",
              comment="CONTROL: a form with one Latin-1 byte (Montréal as E9). UTF-8 validation scores it 3,\n"
                      "under the blocking threshold of 5, so it passes on both versions with their defaults.\n"
                      "(Not behind a numeric Host: those 3 points on top make 6. See 13-get-non-utf8.)"),
        check("v4-latin1-two-fields", "POST", "/waf-fp/profile", ctype=form_ct, body_file="latin1-two.txt",
              comment="4.31 only: a form with two Latin-1 bytes (Montréal, Résumé). CRS 4.28 and later validate\n"
                      "UTF-8 by default: rule 920250 scores 3 per field, so two fields reach 5."),
    ]
    write(f, "Requests that one CRS version flags and the other passes (#79).\n\n"
             "v33-* are flagged by CRS 3.3.5 and pass on 4.31. v4-* are flagged by CRS 4.31 and pass\n"
             "on 3.3.5. Each comment names the rule and why it changed. These are the cases where\n"
             "upgrading CRS (or staying on it) turns a false positive on or off.\n\n"
             "Both Latin-1 bodies are files under bodies/ because YAML text cannot hold a byte that\n"
             "is not UTF-8.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------- 27 multipart file uploads
    f = "27-multipart-file-uploads.k6.yaml"
    up_ct = "multipart/form-data; boundary=fp-upload-79"
    uploads = [(field, fname, ct, open(os.path.join(PARTS, fname), encoding="utf-8", newline="").read())
               for fname, _, ct, field in part_specs]

    def upload(name, parts, comment, method="POST"):
        write_part(f"{name}.txt", multipart_uploads(parts, boundary="fp-upload-79"))
        return check(name, method, f"/waf-fp/upload/{name.removeprefix('up-')}", body_file=f"{name}.txt", ctype=up_ct, comment=comment)

    checks = [upload(f"up-{field}", [("file", fname, ct, content)],
                     f"one file upload ({fname}) whose content is the {field} payload"
                     + ("; CRS 4.x blocks it by the .yaml in its name (rule 932180), not by its content" if field == "yaml" else ""))
              for field, fname, ct, content in uploads]
    checks += [upload(f"up-all-six-{m.lower()}", [(field, fname, ct, content) for field, fname, ct, content in uploads],
                      f"the six payloads as six file uploads in one request, over {m}. CRS 4.x blocks it by the\n"
                      ".yaml in the name of one part (rule 932180); 3.3.5 passes it", m)
               for m in ["POST", "PUT", "PATCH", "DELETE"]]
    big_csv = "id,name,amount\n" + "".join(f"{i},Ann's \"cafe\" {i},{i * 1.5:.2f}\n" for i in range(4500))
    checks += [
        upload("up-field-with-keywords-and-a-file",
               [("comment", None, None, PHRASES[1]), ("receipt", "receipt.csv", "text/csv", "id,amount\n17,42.50\n")],
               "one text FIELD with keyword prose, next to a CSV file upload: CRS flags this one,\n"
               "because of the field (942270). It is the positive control of this file, the one\n"
               "case here that stock CRS flags on every version."),
        upload("up-file-over-128kb", [("export", "export.csv", "text/csv", big_csv)],
               "a 140 KB CSV file upload, past the 128 KB limit for bodies that are not file uploads:\n"
               "file parts do not count towards it"),
    ]
    write(f, "multipart/form-data bodies whose parts are FILE uploads (#79), kept in their own file.\n\n"
             "The form-field form of these cases is in 04-multipart-embedded.native.yaml. Here every\n"
             "part has a filename, and OWASP CRS does not look inside file parts at all: whatever the\n"
             "file holds, its content is not judged. What CRS 4.x does judge is the file NAME: its\n"
             "rule 932180 (restricted file upload) blocks config.yaml, while 3.3.5 passes it. These\n"
             "are positive tests for a WAF that does scan uploads (malware scanning, content\n"
             "inspection), and the proof for every other multipart case in the pack that a\n"
             "payload sent as a file would not be looked at.\n\n"
             "The bodies are in bodies/up-*.txt (CRLF) and are sent byte for byte via body_file,\n"
             "on any method, by both executors.\n\n" + note(K6_NOTE, f), checks)

    # ---------------------------------------------------- 28 encoded payloads
    f = "28-encoded-payloads.k6.yaml"
    state = b64('{"type":"alert","select":"all"}')
    plain = '{"type":"alert","select":"all"}'
    put(PARTS, "gzip-keywords.json.gz", gzip.compress(jp({"note": PHRASES[1], "items": [PHRASES[0], PHRASES[6]]}).encode(), mtime=0))
    checks = [
        check("encoded-base64-state-oauth-callback", "GET", "/waf-fp/oauth/callback?state=" + quote_plus(state) + "&code=" + hex32[:20],
              comment="an OAuth callback whose state is base64 of {\"type\":\"alert\",\"select\":\"all\"}"),
        check("encoded-base64-json-in-json-field", "POST", "/waf-fp/encoded/json", jp({"name": "display-settings", "payload": state}), json_ct,
              comment="the same base64 as one JSON field"),
        check("encoded-base64-json-in-form-field", "POST", "/waf-fp/encoded/form", "payload=" + quote_plus(state), form_ct,
              comment="the same base64 as one form field"),
        check("encoded-base64-body", "POST", "/waf-fp/encoded/body", state + "\n", "text/plain",
              comment="a body that is nothing but the base64 text, declared text/plain. Stock CRS refuses that\n"
                      "Content-Type (920420); this one is for a WAF that allows it"),
        check("encoded-hex-in-form-field", "POST", "/waf-fp/encoded/form", "payload=" + plain.encode().hex(), form_ct,
              comment="the same JSON as hex digits"),
        check("encoded-json-unicode-escapes", "POST", "/waf-fp/encoded/json",
              '{"type":"\\u0061\\u006c\\u0065\\u0072\\u0074","select":"all"}', json_ct,
              comment="the same JSON with \"alert\" written as \\u escapes, which every JSON parser decodes"),
        check("encoded-jwt-in-bearer-header", "GET", "/waf-fp/encoded/me", headers={"Authorization": "Bearer " + jwt},
              comment="a JWT in an Authorization header (base64url segments)"),
        check("encoded-basic-auth-header", "GET", "/waf-fp/encoded/me",
              headers={"Authorization": "Basic " + b64("user@example.com:app-token-1234")},
              comment="HTTP Basic authentication (base64 of user and password)"),
        check("encoded-base64-cookie", "GET", "/waf-fp/encoded/prefs", headers={"Cookie": "prefs=" + quote(state)},
              comment="a base64 cookie value"),
        check("encoded-gzip-json-body", "POST", "/waf-fp/encoded/gzip", ctype=json_ct, body_file="gzip-keywords.json.gz",
              headers={"Content-Encoding": "gzip"},
              comment="a gzip-compressed JSON body with keyword prose, as some clients send large bodies.\n"
                      "Stock CRS does not decompress request bodies: it answers 400 (rule 200002)"),
    ]
    write(f, "Payloads that reach the WAF inside an encoding (#79): positive tests.\n\n"
             "Base64, hex, \\u escapes, JWTs and gzip hold ordinary content here, the same keywords\n"
             "as the rest of the pack. A WAF can only judge what it decodes: stock CRS decodes none\n"
             "of these, so none is flagged for its content. That makes them positive tests for a WAF\n"
             "that does decode (base64 in a parameter, a compressed request body), and the reason\n"
             "a keyword hidden in an encoding is invisible to one that does not.\n\n"
             "Stock CRS does block two of them for what they are: encoded-base64-body, because\n"
             "text/plain is not an allowed request Content-Type (920420), and encoded-gzip-json-body,\n"
             "which it cannot decompress (200002).\n\n"
             "The same JSON sent as plain text in a parameter is flagged on CRS: get-base64-json-param\n"
             "in 14-get-embedded-json.native.yaml.\n\n" + note(K6_NOTE, f), checks)

    # ----------------------------------------------------- 29 entropy plus rules
    f = "29-uri-entropy-with-rules.k6.yaml"
    token = "J7kQ9tV2mL6xR3pW8cN4hY5dA1fG0sB"
    checks = [
        check("entropy-fp-920-v33-percent-u-legacy-search", "POST",
              f"/waf-fp/legacy/Search.aspx?term=%u00e9cole&fp_token={token}",
              "dept=%u00e9tude", form_ct,
              comment="Expected rule: 920220, 920240 on CRS 3.3.10; the token keeps this URI high entropy."),
        check("entropy-fp-921-whole-multipart", "POST",
              f"/waf-fp/chunked/whole-multipart?fp_token={token}", ctype=field_mp_ct,
              body_file="mp-all-six.txt",
              comment="Expected rule: 921120 on CRS 3.3.10 and 4.31.0; the token keeps this URI high entropy."),
        check("entropy-fp-930-v4-ai-assistant-config-path", "GET",
              f"/waf-fp/repos/acme/shop/contents/.claude/settings.json?fp_token={token}",
              comment="Expected rule: 930130, 930140 on CRS 4.31.0; the token keeps this URI high entropy."),
        check("entropy-fp-931-get-base64-json-param", "GET",
              f"/waf-fp/?state=eyJ0eXBlIjoiYWxlcnQiLCJzZWxlY3QiOiJhbGwifQ%3D%3D&redirect_uri="
              f"https%3A%2F%2Fapp.example.com%2Fcallback%3F&fp_token={token}",
              comment="Expected rule: 931120 on CRS 3.3.10 and 4.31.0; the token keeps this URI high entropy."),
        check("entropy-fp-932-v4-approx-delta-in-report", "POST",
              f"/waf-fp/reports?fp_token={token}", "change=~-12%25", form_ct,
              comment="Expected rule: 932270 on CRS 4.31.0; the token keeps this URI high entropy."),
        check("entropy-fp-933-v33-markdown-link-in-comment", "POST",
              f"/waf-fp/comments?fp_token={token}",
              "text=See+%5Bthe+MockForge+docs%5D%28https%3A%2F%2Fmockforge.dev%2Fdocs%29+for+details.", form_ct,
              comment="Expected rule: 933210 on CRS 3.3.10; the token keeps this URI high entropy."),
        check("entropy-fp-934-v4-ejs-include-in-template", "POST",
              f"/waf-fp/templates/preview?fp_token={token}",
              '{"body": "<%= user.name.toUpperCase() %>"}', json_ct,
              comment="Expected rule: 934200 on CRS 4.31.0; the token keeps this URI high entropy."),
        check("entropy-fp-941-v4-alert-in-prose", "POST",
              f"/waf-fp/alerts/config?fp_token={token}",
              "rule=Send+an+alert+%28email%29+when+the+queue+is+full", form_ct,
              comment="Expected rule: 941390 on CRS 4.31.0; the token keeps this URI high entropy."),
        check("entropy-fp-942-v33-json-list-with-union-in-tag", "GET",
              f"/waf-fp/tags?types=%5B%22union%22%2C%22local%22%5D&fp_token={token}",
              comment="Expected rule: 942190 on CRS 3.3.10; the token keeps this URI high entropy."),
    ]
    write(f, "High-entropy request targets with benign content that stock CRS signatures match.\n"
             "The 20-uri-entropy file remains the pass-through control.\n"
             "Groups 943 and 944 have no benign paranoia-level-1 trigger in this pack's reference set.\n\n" + note(K6_NOTE, f), checks)

    # ------------------------------------------- 30 streaming, PHP-tag bytes
    f = "30-streaming-php-tag-bytes.k6.yaml"
    checks = [
        stream("stream-php-tag-progressive-download", "/waf-fp/stream/php-tag/progressive-download",
               "video/mp4", "the 1.3 MB progressive download of file 25, with \"<?php \" at byte 1024"),
        stream("stream-php-tag-video-segment", "/waf-fp/stream/php-tag/video-segment", "video/mp4",
               "the 1.2 MB video segment of file 25, with \"<?php \" at byte 1024"),
        stream("stream-php-tag-head-video-segment", "/waf-fp/stream/php-tag/video-segment", "video/mp4",
               "HEAD of that segment. The origin sends no body for a HEAD, so a WAF that flags it\n"
               "fetched or inspected the GET body: a proxy that turns HEAD into GET upstream does\n"
               "that.", method="HEAD"),
    ]
    write(f, "Streaming responses whose binary bytes hold a PHP open tag (#79): known response-rule hits.\n\n"
             "Compressed video is random-looking bytes, and random bytes hold \"<?\" about once in\n"
             "every 64 KB. CRS rule 953120 (\"PHP source code leakage\") matches \"<?\" in any\n"
             "response body the WAF inspects: \"<\\?(?!xml)\" in CRS 3.3, \"<\\?(?:=|php)?\\s+\"\n"
             "in 4.x. A WAF that inspects video/mp4 flagged the video cases of file 25 for it on\n"
             "CRS 3.3.10 in #79. File 25 now sends bytes with no \"?\" in them; these cases keep\n"
             "the hit, on purpose and at a fixed place: \"<?php \" at byte 1024 of the first\n"
             "chunk, which both patterns match, and none of the media signatures (GIF, FWS, ...)\n"
             "that stop the 3.3 rule. Use them to test what the WAF does with a response-rule\n"
             "hit on a stream: an exclusion for video/mp4, logging, or cutting the stream.\n\n"
             "Stock CRS inspects text/plain, text/html and text/xml responses only\n"
             "(SecResponseBodyMimeType), so on the stock image these pass with no rule at all.\n"
             "With video/mp4 added to that list (MODSEC_RESP_BODY_MIMETYPE in the image), both GET\n"
             "cases fire 953120 and 959100 on 3.3.10 and 4.31.0.\n\n" +
          origin_note(f, why=" (k6 adds --use-k6)"), checks)

    # The pack is what this script writes: a renamed case must not leave its old file behind.
    for directory in (CHECKS, PARTS):
        for fname in os.listdir(directory):
            path = os.path.join(directory, fname)
            if os.path.isfile(path) and path not in WRITTEN:
                os.remove(path)


if __name__ == "__main__":
    main()
