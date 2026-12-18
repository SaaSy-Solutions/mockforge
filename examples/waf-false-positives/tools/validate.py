#!/usr/bin/env python3
"""Validate the WAF false-positive pack: every body and every embedded payload must parse.

Usage: python3 tools/validate.py [PACK_DIR]
Needs PyYAML. GraphQL is parsed with graphql-core when installed
(pip install graphql-core); without it, GraphQL gets a brace-balance check.
Exits non-zero on the first class of failure, after printing every problem.
"""

import base64
import gzip
import json
import math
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
# Every request carries one header naming its case (#79). HTTP header names are
# case-insensitive, so the YAML uses one spelling of it everywhere.
CASE_HEADER = "X-Waf-Fp-Case"
# The one file whose multipart parts may have a filename (a file upload).
FILE_UPLOAD_FILES = "27-"
problems = []
stats = {"files": 0, "checks": 0, "bodies": 0, "embedded": 0, "uploads": 0, "queries": 0,
         "body_files": 0, "raw_paths": 0, "header_lists": 0, "chunked": 0, "expected_headers": 0,
         "file_parts": 0, "latin1_bodies": 0, "gzip_bodies": 0}
all_names = {}
entropies = []
# The file being validated: rules that depend on which file a check is in.
current = {"file": "", "k6": False}


def fail(where, msg):
    problems.append(f"{where}: {msg}")


def entropy(text):
    """Shannon entropy in bits per character (0 to 8)."""
    counts = {}
    for ch in text:
        counts[ch] = counts.get(ch, 0) + 1
    n = len(text)
    return -sum(c / n * math.log2(c / n) for c in counts.values())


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
    try:
        doc = yaml.safe_load(s)
    except yaml.YAMLError:
        return "text"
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


def header_pairs(c):
    """The check's headers as ordered (name, value) pairs; `headers` is a map or a list of pairs."""
    h = c.get("headers") or {}
    if isinstance(h, dict):
        return list(h.items())
    for pair in h:
        if not (isinstance(pair, list) and len(pair) == 2 and all(isinstance(x, str) for x in pair)):
            raise ValueError(f"header list entries must be [name, value] string pairs, got {pair!r}")
    return [tuple(p) for p in h]


def validate_body(c, where, body=None):
    body = c["body"] if body is None else body
    pairs = header_pairs(c)
    cts = [v for k, v in pairs if k.lower() == "content-type"]
    # Several Content-Type lines: the payload matches one of them, like a comma list.
    ct = ", ".join(cts).lower() if cts else "application/json"
    name = c["name"]
    stats["bodies"] += 1
    if "," in ct:
        # A Content-Type list: the payload matches one of the listed types.
        sniff_and_parse(body, where)
        return
    if ct.startswith("multipart/form-data"):
        validate_multipart_fields(body, ct, where)
        return
    if name.startswith("encoded-") and ct.split(";")[0].strip() in ("application/octet-stream", "application/base64", "text/plain"):
        # A body that is nothing but base64 text (28-encoded-payloads).
        base64.b64decode(body.strip(), validate=True)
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
        if not isinstance(doc, (dict, list)):
            raise ValueError("YAML body is not a mapping or a list")
        walk_json(doc, where, 1)
        if isinstance(doc, dict):
            for k in ("document", "raw_form", "query"):
                if k in doc:
                    sniff_and_parse(doc[k], f"{where}.{k}", 1)
    elif "graphql" in ct or "graphql" in name:
        parse_graphql(body, where)
    else:
        # A comma list whose payload matches the second type, or a custom type.
        sniff_and_parse(body, where)


def validate_multipart_fields(body, ct, where):
    """A multipart/form-data body: CRLF line endings, the boundary from the header,
    and each part parsed by its own Content-Type. A part with a filename is a file
    upload, which a WAF running OWASP CRS does not inspect, so parts have no
    filename except in the one file that exists to test that (#79)."""
    m = re.search(r'boundary=("?)([^";]+)\1', ct)
    if not m:
        raise ValueError("multipart Content-Type without a boundary")
    boundary = m.group(2)
    if "\r\n" not in body or re.search(r"(?<!\r)\n", body.split(f"--{boundary}--")[0]):
        raise ValueError("multipart body must use CRLF line endings")
    parse_multipart(body, where, boundary)
    for i, part in enumerate(body.split(f"--{boundary}")[1:-1]):
        head, _, content = part[2:].partition("\r\n\r\n")
        content = content[:-2] if content.endswith("\r\n") else content
        if "filename=" in head:
            if not current["file"].startswith(FILE_UPLOAD_FILES):
                raise ValueError(f"part {i} has a filename (a file upload, which CRS does not inspect); make it a field, "
                                 f"or move the case to a {FILE_UPLOAD_FILES} file")
            stats["file_parts"] += 1
        pm = re.search(r"(?im)^Content-Type:\s*(.+)$", head)
        part_ct = pm.group(1).strip() if pm else "text/plain"
        sub = {"name": f"part{i}", "body": content, "headers": {"Content-Type": part_ct}}
        if part_ct.lower().startswith("multipart/"):
            parse_multipart(content.replace("\r\n", "\n"), f"{where}/part{i}")
            stats["embedded"] += 1
        elif part_ct.lower().startswith("text/plain"):
            pass
        else:
            validate_body(sub, f"{where}/part{i}")


def validate_path(c, where):
    path = c["path"]
    if not path.startswith("/"):
        raise ValueError("path must start with /")
    # One prefix lets a WAF rule match every request in the pack (#79).
    if path != "/waf-fp" and not path.startswith(("/waf-fp/", "/waf-fp?")):
        raise ValueError("path must start with /waf-fp")
    q = urlsplit(path).query
    if current["file"].startswith(("20-", "29-")):
        # The original entropy-only examples and the rule-bearing variants use opaque URI tokens.
        value = entropy(path)
        entropies.append(value)
        if current["file"].startswith("29-") and value < 4.2:
            fail(where, f"URI entropy is {value:.2f} bits per character; expected at least 4.2")
    if not q:
        return
    stats["queries"] += 1
    for piece in q.split("&"):
        k, _, v = piece.partition("=")
        unquote_to_bytes(k)
        unquote_to_bytes(v)


def decode_raw_path(raw):
    """Mirror of the bench's raw_path decoder: \\xHH is one byte, \\\\ is a backslash."""
    out = bytearray()
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch == "\\":
            nxt = raw[i + 1:i + 2]
            if nxt == "\\":
                out.append(0x5C)
                i += 2
            elif nxt in ("x", "X") and re.fullmatch(r"[0-9A-Fa-f]{2}", raw[i + 2:i + 4]):
                out.append(int(raw[i + 2:i + 4], 16))
                i += 4
            else:
                raise ValueError(f"bad escape at offset {i}")
        else:
            out.extend(ch.encode("utf-8"))
            i += 1
    return bytes(out)


def validate_raw_path(c, where, k6):
    raw = c["raw_path"]
    stats["raw_paths"] += 1
    b = decode_raw_path(raw)
    if not b.startswith(b"/waf-fp"):
        raise ValueError("raw_path must start with /waf-fp")
    bad = [x for x in b if x <= 0x20 or x == 0x7F]
    if bad:
        raise ValueError(f"raw_path contains space/control byte 0x{bad[0]:02X}")
    if k6:
        raise ValueError("raw_path belongs in a .native.yaml file (k6 cannot send raw bytes)")
    try:
        b.decode("utf-8")
        is_utf8 = True
    except UnicodeDecodeError:
        is_utf8 = False
    if is_utf8 and b'"' not in b:
        raise ValueError("raw_path in this pack should carry a non-UTF-8 byte or a raw quote; otherwise use path")
    if "\\" in raw and not re.search(r"\\x[0-9A-Fa-f]{2}", raw):
        raise ValueError("raw_path has a backslash that is not an escape")


def validate_chunked(c, where, k6):
    """`chunked`: Transfer-Encoding: chunked framing for the body (#79), native executor only.
    Mirrors what the bench refuses at load time, so a mistake names the check, not the run."""
    ch = c["chunked"]
    stats["chunked"] += 1
    if k6:
        raise ValueError("chunked belongs in a .native.yaml file (k6 decides the framing of a body itself)")
    if not isinstance(ch, dict):
        raise ValueError("chunked must be a map")
    unknown = sorted(set(ch) - {"size", "delay_ms", "extension", "trailers"})
    if unknown:
        raise ValueError(f"unknown chunked field(s): {unknown}")
    if c.get("body") is None and c.get("body_file") is None:
        raise ValueError("chunked needs a body or a body_file to send")
    if c.get("uploads") or c.get("upload"):
        raise ValueError("chunked cannot be combined with uploads")
    size = ch.get("size", 1024)
    if not isinstance(size, int) or isinstance(size, bool) or size < 1:
        raise ValueError("chunked.size must be an integer of at least 1")
    delay = ch.get("delay_ms", 0)
    if not isinstance(delay, int) or isinstance(delay, bool) or delay < 0:
        raise ValueError("chunked.delay_ms must be an integer of 0 or more")
    for k, v in header_pairs(c):
        if k.lower() == "content-length":
            raise ValueError("a chunked request has no Content-Length: both together is a request-smuggling shape")
        if k.lower() == "transfer-encoding" and v.strip().lower() != "chunked":
            raise ValueError(f"chunked sends Transfer-Encoding: chunked, the check says '{v}'")
    ext = ch.get("extension")
    if ext is not None and (not isinstance(ext, str) or not ext.strip() or any(x in ext for x in ";\r\n\0")):
        raise ValueError("chunked.extension must be one chunk extension such as note=1 (no ';')")
    trailers = ch.get("trailers")
    if trailers is not None:
        if not (isinstance(trailers, list) and all(isinstance(p, list) and len(p) == 2 for p in trailers)):
            raise ValueError("chunked.trailers must be a list of [name, value] pairs")
        for name, value in trailers:
            if not isinstance(name, str) or not name.strip() or name.strip().lower() in (
                    "content-length", "transfer-encoding", "trailer", "host"):
                raise ValueError(f"trailer '{name}' is a framing or routing field (RFC 9110 forbids it in a trailer); pick another name")
            if any(x in str(name) + str(value) for x in "\r\n\0"):
                raise ValueError(f"trailer '{name}' contains CR, LF or NUL")


def validate_body_file(c, where):
    stats["body_files"] += 1
    rel = c["body_file"]
    if c.get("body") is not None:
        raise ValueError("body and body_file are mutually exclusive")
    # Resolved against the YAML file, which lives in checks/.
    p = os.path.normpath(os.path.join(PACK, "checks", rel))
    if not os.path.isfile(p):
        raise ValueError(f"body_file missing: {rel}")
    if not p.startswith(os.path.join(PACK, "bodies") + os.sep):
        raise ValueError("body_file must point into bodies/")
    raw = open(p, "rb").read()
    if rel.endswith(".gz"):
        # A gzip-compressed JSON body (28-encoded-payloads).
        stats["gzip_bodies"] += 1
        validate_body(c, where, body=gzip.decompress(raw).decode("utf-8"))
    elif rel.rsplit("/", 1)[-1].startswith("latin1-"):
        # A form body holding bytes that are not UTF-8 (26-crs-3-3-vs-4-31).
        stats["latin1_bodies"] += 1
        try:
            raw.decode("utf-8")
        except UnicodeDecodeError:
            parse_form(raw.decode("latin-1"), where)
        else:
            raise ValueError("a latin1- body file must hold at least one byte that is not UTF-8")
    else:
        validate_body(c, where, body=raw.decode("utf-8"))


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
        where = f"bodies/{f}"
        try:
            if f.endswith(".gz"):
                walk_json(json.loads(gzip.decompress(raw).decode("utf-8")), where, 1)
            elif f.startswith("latin1-"):
                try:
                    raw.decode("utf-8")
                except UnicodeDecodeError:
                    parse_form(raw.decode("latin-1"), where)
                else:
                    raise ValueError("holds no byte outside UTF-8")
            else:
                text = raw.decode("utf-8")
                if f.endswith(".json"):
                    walk_json(json.loads(text), where, 1)
                elif f.endswith(".xml"):
                    sniff_and_parse(text, where)
                elif f.endswith(".yaml"):
                    yaml.safe_load(text)
                elif f.endswith(".graphql"):
                    parse_graphql(text, where)
                elif f.endswith(".form"):
                    parse_form(text, where)
                elif f == "form.txt":
                    parse_form(text, where, expect=256)
                elif f.startswith(("mp-", "up-")) or "multipart" in f:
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
        current["file"], current["k6"] = f, f.endswith(".k6.yaml")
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
            if c["name"] in all_names:
                fail(where, f"the name is also used in {all_names[c['name']]} (case names must be unique in the pack)")
            all_names[c["name"]] = f
            if c["method"] not in ("GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"):
                fail(where, f"unsupported method {c['method']}")
            k6 = current["k6"]
            if k6 and c.get("uploads"):
                fail(where, "uploads belong in .native.yaml files")
            if "${" in (c.get("body") or "") + c["path"] + (c.get("raw_path") or ""):
                fail(where, "contains ${, which the bench treats as a substitution token")
            eh = c.get("expected_headers") or {}
            if not isinstance(eh, dict) or not all(isinstance(k, str) and isinstance(v, str) and v for k, v in eh.items()):
                fail(where, "expected_headers must be a map of header name to a regular expression")
            elif eh:
                stats["expected_headers"] += 1
            try:
                validate_path(c, where)
                pairs = header_pairs(c)
                # One header names the case, in one spelling, with the check's own name in it (#79).
                if [k for k, _ in pairs if k.lower() == CASE_HEADER.lower()] != [CASE_HEADER]:
                    raise ValueError(f"the case header must appear once and be spelled {CASE_HEADER}")
                if [v for k, v in pairs if k.lower() == CASE_HEADER.lower()] != [c["name"].split(":", 1)[-1]]:
                    raise ValueError(f"the {CASE_HEADER} header must carry exactly the check's name")
                if isinstance(c.get("headers"), list) and pairs[0][0] != CASE_HEADER:
                    raise ValueError(f"in a header list the {CASE_HEADER} header comes first")
                if isinstance(c.get("headers"), list):
                    stats["header_lists"] += 1
                    hnames = [k.lower() for k, _ in pairs]
                    if k6 and len(hnames) != len(set(hnames)):
                        raise ValueError("a repeated header belongs in a .native.yaml file (k6 joins repeats)")
                if c.get("raw_path") is not None:
                    validate_raw_path(c, where, k6)
                if c.get("chunked") is not None:
                    validate_chunked(c, where, k6)
                if c.get("body") is not None:
                    validate_body(c, where)
                if c.get("body_file") is not None:
                    validate_body_file(c, where)
                validate_uploads(c, where)
            except Exception as e:  # noqa: BLE001
                fail(where, f"{type(e).__name__}: {e}")
    validate_parts()

    if os.path.exists(os.path.join(PACK, "workarounds.sh")):
        fail("workarounds.sh", "should not exist: every case is expressible in the YAML checks now")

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
          f"body_files={stats['body_files']} raw_paths={stats['raw_paths']} header_lists={stats['header_lists']} "
          f"chunked={stats['chunked']} expected_headers={stats['expected_headers']} file_parts={stats['file_parts']} "
          f"latin1_bodies={stats['latin1_bodies']} gzip_bodies={stats['gzip_bodies']} "
          f"query_strings={stats['queries']} graphql_parser={'graphql-core' if gql_parse else 'brace-check'}")
    if entropies:
        low, mid, high = min(entropies), sorted(entropies)[len(entropies) // 2], max(entropies)
        print(f"uri_entropy_bits_per_char: min={low:.2f} median={mid:.2f} max={high:.2f} over {len(entropies)} targets")
        if low < 3.0:
            fail("20-uri-entropy", f"a target has an entropy of only {low:.2f} bits per character")
    if problems:
        print(f"{len(problems)} problem(s):")
        for p in problems:
            print("  " + p)
        sys.exit(1)
    print("OK: every YAML file, body, embedded payload and part file parsed.")


if __name__ == "__main__":
    main()
