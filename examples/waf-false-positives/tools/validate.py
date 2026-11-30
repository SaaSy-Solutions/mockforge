#!/usr/bin/env python3
"""Validate the WAF false-positive pack: every body and every embedded payload must parse.

Usage: python3 tools/validate.py [PACK_DIR]
Needs PyYAML. GraphQL is parsed with graphql-core when installed
(pip install graphql-core); without it, GraphQL gets a brace-balance check.
Exits non-zero on the first class of failure, after printing every problem.
"""

import json
import os
import re
import sys
import xml.etree.ElementTree as ET
from urllib.parse import parse_qsl, unquote_to_bytes, urlsplit

import yaml

try:
    from graphql import parse as gql_parse
except ImportError:  # pragma: no cover
    gql_parse = None

PACK = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), ".."))
problems = []
stats = {"files": 0, "checks": 0, "bodies": 0, "embedded": 0, "uploads": 0, "queries": 0}


def fail(where, msg):
    problems.append(f"{where}: {msg}")


def parse_graphql(text, where):
    if gql_parse:
        gql_parse(text)
    elif text.count("{") != text.count("}") or text.count("(") != text.count(")"):
        raise ValueError("unbalanced GraphQL")


def parse_multipart(text, where, boundary=None):
    if boundary is None:
        m = re.match(r"--([^\r\n]+)\r?\n", text)
        if not m:
            raise ValueError("no opening boundary")
        boundary = m.group(1)
    eol = "\r\n" if "\r\n" in text else "\n"
    if not text.rstrip("\r\n").endswith(f"--{boundary}--"):
        raise ValueError("no closing boundary")
    parts = text.split(f"--{boundary}")[1:-1]
    if not parts:
        raise ValueError("no parts")
    for p in parts:
        if not p.startswith(eol) or (eol + eol) not in p:
            raise ValueError("part without header/body separator")
        if "Content-Disposition: form-data; name=" not in p:
            raise ValueError("part without Content-Disposition")
    return len(parts)


def parse_form(text, where, expect=None):
    pairs = parse_qsl(text, keep_blank_values=True, strict_parsing=True)
    if expect is not None and len(pairs) != expect:
        raise ValueError(f"expected {expect} pairs, got {len(pairs)}")
    return pairs


def sniff_and_parse(text, where, depth=0):
    """Parse a string according to what it is, then recurse into embedded strings."""
    s = text.strip()
    if s.startswith("<?xml") or s.startswith("<"):
        root = ET.fromstring(s.encode("utf-8"))
        stats["embedded"] += depth > 0
        for el in root.iter():
            if el.text and el.text.strip() and len(el.text.strip()) > 20:
                sniff_and_parse(el.text, f"{where}/<{el.tag}>", depth + 1)
        return "xml"
    if s.startswith("--"):
        parse_multipart(text, where)
        stats["embedded"] += depth > 0
        return "multipart"
    if s.startswith(("query ", "mutation ", "{")) and not s.startswith('{"') and not s.startswith("{\n"):
        parse_graphql(s, where)
        stats["embedded"] += depth > 0
        return "graphql"
    if s.startswith(("query ", "mutation ")):
        parse_graphql(s, where)
        stats["embedded"] += depth > 0
        return "graphql"
    try:
        obj = json.loads(s)
        if isinstance(obj, (dict, list)):
            stats["embedded"] += depth > 0
            walk_json(obj, where, depth + 1)
            return "json"
    except ValueError:
        pass
    if "=" in s and "\n" not in s and " " not in s:
        pairs = parse_form(s, where)
        stats["embedded"] += depth > 0
        for k, v in pairs:
            if len(v) > 20:
                sniff_and_parse(v, f"{where}&{k}", depth + 1)
        return "form"
    doc = yaml.safe_load(s)
    if isinstance(doc, (dict, list)):
        stats["embedded"] += depth > 0
        walk_json(doc, where, depth + 1)
        return "yaml"
    return "text"


EMBED_KEYS = {"payload", "document", "query_string", "raw_form", "config", "query", "nested_json", "xml",
              "urlencoded", "multipart", "yaml", "graphql", "filter", "form", "state"}


def walk_json(obj, where, depth):
    if isinstance(obj, dict):
        for k, v in obj.items():
            if isinstance(v, str) and k in EMBED_KEYS and len(v) > 20:
                kind = sniff_and_parse(v, f"{where}.{k}", depth)
                if k == "query_string" or k == "urlencoded":
                    parse_form(v, where, expect=256)
                if kind == "text":
                    fail(where, f"embedded value {k!r} did not parse as a structured payload")
            else:
                walk_json(v, f"{where}.{k}", depth)
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            walk_json(v, f"{where}[{i}]", depth)


def validate_body(c, where):
    body = c["body"]
    hdrs = {k.lower(): v for k, v in (c.get("headers") or {}).items()}
    ct = hdrs.get("content-type", "application/json").lower()
    name = c["name"]
    stats["bodies"] += 1
    if "," in ct:
        # A Content-Type list: the payload matches one of the listed types.
        sniff_and_parse(body, where)
        return
    if "json" in ct.split(",")[0] or (ct in ("foo/test.abc.xyz", "abc.xyz/xyz.abc") and body.lstrip().startswith(("{", "["))):
        if "graphql" in ct.split(",")[0] and not body.lstrip().startswith("{"):
            parse_graphql(body, where)
            return
        walk_json(json.loads(body), where, 1)
    elif "xml" in ct.split(",")[0] or (body.lstrip().startswith("<") and "xml" in name):
        sniff_and_parse(body, where)
    elif "x-www-form-urlencoded" in ct.split(",")[0] or "urlencoded" in name or "form" in name:
        pairs = parse_form(body, where)
        if name.endswith("256") or "urlencoded" in name or "256" in name or "list-form" in name:
            if len(pairs) != 256 and "form-with" not in name and "form-all" not in name:
                raise ValueError(f"expected 256 pairs, got {len(pairs)}")
        for k, v in pairs:
            if len(v) > 20:
                sniff_and_parse(v, f"{where}&{k}", 1)
    elif "yaml" in ct.split(",")[0] or "yaml" in name:
        doc = yaml.safe_load(body)
        if not isinstance(doc, dict):
            raise ValueError("YAML body is not a mapping")
        walk_json(doc, where, 1)
        for k in ("document", "raw_form", "query"):
            if k in doc:
                sniff_and_parse(doc[k], f"{where}.{k}", 1)
    elif "graphql" in ct or "graphql" in name:
        parse_graphql(body, where)
    else:
        # A comma list whose payload matches the second type, or a custom type.
        sniff_and_parse(body, where)


def validate_path(c, where):
    path = c["path"]
    if not path.startswith("/"):
        raise ValueError("path must start with /")
    # One prefix lets a WAF rule match every request in the pack (#79).
    if path != "/waf-fp" and not path.startswith(("/waf-fp/", "/waf-fp?")):
        raise ValueError("path must start with /waf-fp")
    q = urlsplit(path).query
    if not q:
        return
    stats["queries"] += 1
    for piece in q.split("&"):
        k, _, v = piece.partition("=")
        unquote_to_bytes(k)
        unquote_to_bytes(v)


def validate_uploads(c, where):
    for u in c.get("uploads") or []:
        stats["uploads"] += 1
        p = os.path.normpath(os.path.join(PACK, "checks", u["path"]))
        if not os.path.isfile(p):
            raise ValueError(f"upload file missing: {u['path']}")


def validate_parts():
    d = os.path.join(PACK, "bodies")
    for f in sorted(os.listdir(d)):
        p = os.path.join(d, f)
        raw = open(p, "rb").read()
        text = raw.decode("utf-8")
        where = f"bodies/{f}"
        try:
            if f.endswith(".json"):
                walk_json(json.loads(text), where, 1)
            elif f.endswith(".xml"):
                sniff_and_parse(text, where)
            elif f.endswith(".yaml"):
                yaml.safe_load(text)
            elif f.endswith(".graphql"):
                parse_graphql(text, where)
            elif f == "form.txt":
                parse_form(text, where, expect=256)
            elif "multipart" in f:
                if b"\r\n" not in raw or re.search(rb"[^\r]\n", raw):
                    raise ValueError("multipart part files must use CRLF line endings throughout")
                parse_multipart(text, where)
        except Exception as e:  # noqa: BLE001
            fail(where, f"{type(e).__name__}: {e}")


def main():
    cdir = os.path.join(PACK, "checks")
    for f in sorted(os.listdir(cdir)):
        if not f.endswith(".yaml"):
            continue
        stats["files"] += 1
        text = open(os.path.join(cdir, f), encoding="utf-8").read()
        doc = yaml.safe_load(text)
        if not isinstance(doc, dict) or not isinstance(doc.get("custom_checks"), list):
            fail(f, "no custom_checks list")
            continue
        names = set()
        for c in doc["custom_checks"]:
            stats["checks"] += 1
            where = f"{f}:{c.get('name')}"
            for key in ("name", "method", "path", "expected_status"):
                if key not in c:
                    fail(where, f"missing {key}")
            if c["name"] in names:
                fail(where, "duplicate name")
            names.add(c["name"])
            if c["method"] not in ("GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"):
                fail(where, f"unsupported method {c['method']}")
            if f.endswith(".k6.yaml") and c.get("body") and c["method"] not in ("POST", "PUT", "PATCH"):
                fail(where, "k6 path drops bodies on this method (#1766)")
            if f.endswith(".k6.yaml") and c.get("uploads"):
                fail(where, "uploads belong in .native.yaml files")
            if "${" in (c.get("body") or "") + c["path"]:
                fail(where, "contains ${, which the bench treats as a substitution token")
            try:
                validate_path(c, where)
                if c.get("body") is not None:
                    validate_body(c, where)
                validate_uploads(c, where)
            except Exception as e:  # noqa: BLE001
                fail(where, f"{type(e).__name__}: {e}")
    validate_parts()

    # Every URL workarounds.sh sends goes under /waf-fp too.
    import re
    sh = os.path.join(PACK, "workarounds.sh")
    if os.path.isfile(sh):
        for n, line in enumerate(open(sh, encoding="utf-8"), 1):
            for m in re.finditer(r'\$TARGET(/[^"\s]*)', line):
                if not re.match(r"/waf-fp(/|\?|$)", m.group(1)):
                    fail(f"workarounds.sh:{n}", "URL path must start with /waf-fp")

    # No em dashes anywhere in the pack's text files.
    for root, _, files in os.walk(PACK):
        for f in files:
            p = os.path.join(root, f)
            try:
                if chr(0x2014) in open(p, encoding="utf-8").read():
                    fail(os.path.relpath(p, PACK), "contains an em dash")
            except UnicodeDecodeError:
                pass

    print(f"files={stats['files']} checks={stats['checks']} bodies={stats['bodies']} "
          f"embedded_payloads_parsed={stats['embedded']} uploads={stats['uploads']} "
          f"query_strings={stats['queries']} graphql_parser={'graphql-core' if gql_parse else 'brace-check'}")
    if problems:
        print(f"{len(problems)} problem(s):")
        for p in problems:
            print("  " + p)
        sys.exit(1)
    print("OK: every YAML file, body, embedded payload and part file parsed.")


if __name__ == "__main__":
    main()
