#!/usr/bin/env python3
"""Generate the WAF false-positive example pack.

Every request here carries ordinary, valid content that a backend accepts,
but that contains words, characters or encodings that WAF signatures commonly
match (SQL keywords in prose, HTML tags inside CDATA, overlong UTF-8 in a
query value, and so on). None of it is an attack payload.

Usage: python3 tools/generate.py [PACK_DIR]   (default: the parent of tools/)

Writes checks/*.yaml (mockforge custom-check files) and bodies/* (multipart
part files referenced by the upload checks). Run tools/validate.py after.
"""

import json
import os
import sys
from urllib.parse import quote, quote_plus, urlencode

PACK = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), ".."))
CHECKS = os.path.join(PACK, "checks")
PARTS = os.path.join(PACK, "bodies")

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
          body_file=None, header_list=None, raw_path=None):
    """One custom check.

    body_file:   file under bodies/ whose exact bytes are the body (resolved against the YAML).
    header_list: ordered [(name, value), ...] sent in order with repeats preserved; replaces
                 `headers` and `ctype`. The case header is added first.
    raw_path:    request target with `\\xHH` byte escapes (single-quoted in the YAML).
    """
    return {
        "name": name, "method": method, "path": path, "body": body, "ctype": ctype,
        "headers": headers or {}, "uploads": uploads or [], "comment": comment, "expected": expected,
        "body_file": body_file, "header_list": header_list, "raw_path": raw_path,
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
            out.append(f"      - [{sq('X-WAF-FP-Case')}, {sq(c['name'])}]")
            for k, v in c["header_list"]:
                out.append(f"      - [{sq(k)}, {sq(v)}]")
        else:
            hdrs = {"X-WAF-FP-Case": c["name"]}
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
    return "\n".join(out) + "\n"


def write(name, header, checks):
    with open(os.path.join(CHECKS, name), "w", encoding="utf-8", newline="\n") as f:
        f.write(render(header, checks))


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
        with open(os.path.join(PARTS, fname), "w", encoding="utf-8", newline="") as f:
            f.write(content)
    # A raw multipart body (CRLF), sent byte for byte through body_file.
    with open(os.path.join(PARTS, "raw-multipart-body.txt"), "w", encoding="utf-8", newline="") as f:
        f.write(multipart_text(crlf=True))
    # Multipart bodies whose parts are form fields (see multipart_fields), one
    # per payload kind and one with all six, sent byte for byte via body_file.
    field_mp_ct = f"multipart/form-data; boundary={MP_BOUNDARY}"
    mp_parts = [(field, ct, content) for _, content, ct, field in part_specs]
    def write_part(fname, text):
        with open(os.path.join(PARTS, fname), "w", encoding="utf-8", newline="") as fh:
            fh.write(text)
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
             "that runs CRS. The bodies are in bodies/mp-*.txt (CRLF) and are sent byte for\n"
             "byte via body_file, on any method, by both executors.\n\n" + note(NATIVE_NOTE, f), checks)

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
        check("dup-ct-multipart", "POST", "/waf-fp/multi-ct/dup-multipart", body_file="raw-multipart-body.txt",
              header_list=[("Content-Type", "application/json"), ("Content-Type", mp_ct)],
              comment="a raw multipart body (CRLF line endings, sent from a file) under two Content-Type lines"),
    ]
    write(f, "Two separate Content-Type header lines with a non-JSON payload matching one.\n"
             "`headers` is an ordered list, so both lines are sent, in order; `body_file`\n"
             "sends the file's exact bytes (CRLF intact).\n\n" +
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
        check("get-utf8-control", "GET", "/waf-fp/encoding?city=Montr%C3%A9al&name=Jos%C3%A9",
              comment="CONTROL: valid UTF-8 (Montréal = Montr%C3%A9al). Should pass everywhere."),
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
             "bytes, see 19-raw-bytes-in-request-target.native.yaml.\n"
             "Some frameworks reject invalid UTF-8 themselves with 400: if your backend does,\n"
             "a WAF block on these is not a false positive for that backend.\n\n" + note(NATIVE_NOTE, f), checks)

    # --------------------------------------------- 14 GET embedded JSON param
    f = "14-get-embedded-json.native.yaml"
    checks = [
        check("control-json-param-encoded", "GET", "/waf-fp/?parameter=%7B%22bar%22%3A42%7D",
              comment="CONTROL: ?parameter={\"bar\":42}, fully percent-encoded. Plain JSON with no keywords:\n"
                      "a WAF should let this through. If it blocks it, it blocks any JSON in a query."),
        check("control-json-param-browser-form", "GET", '/waf-fp/?parameter={"bar":42}',
              comment="CONTROL: the same, written raw; the native executor sends ?parameter={%22bar%22:42}\n"
                      "(quotes encoded, braces kept, which is what browsers do). The k6 path sends the quotes raw."),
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
    write(f, "Query parameters whose value is URL-encoded JSON.\n\n" + note(NATIVE_NOTE, f), checks)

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


if __name__ == "__main__":
    main()
