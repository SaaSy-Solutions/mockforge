#!/usr/bin/env bash
# WAF false-positive cases that the custom-check YAML cannot express today.
# Each one is sent with curl, which puts exactly these bytes on the wire.
#
#   TARGET=https://your-waf.example.com ./workarounds.sh
#   CURL_OPTS="-k" TARGET=https://10.0.0.5 ./workarounds.sh   # extra curl flags
#
# Prints "<status>  <case>" per request. 200 = backend accepted it; a WAF block
# on any of these is a false positive. Tracked for the CLI in #1766 / #1767.
set -euo pipefail

TARGET="${TARGET:?set TARGET, e.g. TARGET=https://your-waf.example.com}"
TARGET="${TARGET%/}"
cd "$(dirname "$0")"
read -r -a EXTRA <<< "${CURL_OPTS:-}"

send() {
  local case_name="$1"; shift
  local code
  code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 15 --path-as-is \
    -H "X-WAF-FP-Case: ${case_name}" ${EXTRA[@]+"${EXTRA[@]}"} "$@" || true)
  printf '%s  %s\n' "${code}" "${case_name}"
}

XML=bodies/order.xml
FORM=bodies/form.txt
YAML=bodies/config.yaml
GQL=bodies/query.graphql
MP=bodies/raw-multipart-body.txt   # CRLF line endings, boundary fp-boundary-79

# 1. Two separate Content-Type header lines with a non-JSON payload matching one.
send dup-ct-json-then-xml   -X POST -H 'Content-Type: application/json' -H 'Content-Type: application/xml' \
  --data-binary @"$XML" "$TARGET/waf-fp/multi-ct/dup-xml"
send dup-ct-xml-then-form   -X POST -H 'Content-Type: application/xml' -H 'Content-Type: application/x-www-form-urlencoded' \
  --data-binary @"$FORM" "$TARGET/waf-fp/multi-ct/dup-form"
send dup-ct-yaml            -X POST -H 'Content-Type: text/plain' -H 'Content-Type: application/yaml' \
  --data-binary @"$YAML" "$TARGET/waf-fp/multi-ct/dup-yaml"
send dup-ct-multipart       -X POST -H 'Content-Type: application/json' -H 'Content-Type: multipart/form-data; boundary=fp-boundary-79' \
  --data-binary @"$MP" "$TARGET/waf-fp/multi-ct/dup-multipart"

# 2. Raw (not percent-encoded) non-UTF-8 bytes in the query string.
#    E9 = Latin-1 'e acute' (invalid as a lone byte in UTF-8); C0 AF = overlong '/'.
send raw-latin1-byte        "$TARGET/waf-fp/encoding?city=Montr$(printf '\xe9')al"
send raw-overlong-slash     "$TARGET/waf-fp/encoding?sep=$(printf '\xc0\xaf')"
send raw-latin1-key         "$TARGET/waf-fp/encoding?r$(printf '\xe9')sum$(printf '\xe9')=yes"

# 3. Non-JSON bodies over DELETE, HEAD and OPTIONS (unusual; many servers ignore
#    or reject a body on HEAD/OPTIONS, so a non-200 may come from the server).
for m in DELETE OPTIONS HEAD; do
  lm=$(printf '%s' "$m" | tr '[:upper:]' '[:lower:]')
  send "${lm}-xml-body"       -X "$m" -H 'Content-Type: application/xml' --data-binary @"$XML" "$TARGET/waf-fp/methods/${lm}/xml"
  send "${lm}-form-body"      -X "$m" -H 'Content-Type: application/x-www-form-urlencoded' --data-binary @"$FORM" "$TARGET/waf-fp/methods/${lm}/form"
  send "${lm}-yaml-body"      -X "$m" -H 'Content-Type: application/yaml' --data-binary @"$YAML" "$TARGET/waf-fp/methods/${lm}/yaml"
  send "${lm}-graphql-body"   -X "$m" -H 'Content-Type: application/graphql' --data-binary @"$GQL" "$TARGET/waf-fp/methods/${lm}/graphql"
  send "${lm}-multipart-body" -X "$m" -H 'Content-Type: multipart/form-data; boundary=fp-boundary-79' --data-binary @"$MP" "$TARGET/waf-fp/methods/${lm}/multipart"
done

# 4. A multipart body under custom top-level content types.
send custom-ct-multipart-foo -X POST -H 'Content-Type: foo/test.abc.xyz; boundary=fp-boundary-79' \
  --data-binary @"$MP" "$TARGET/waf-fp/custom-ct/foo/multipart"
send custom-ct-multipart-abc -X POST -H 'Content-Type: abc.xyz/xyz.abc; boundary=fp-boundary-79' \
  --data-binary @"$MP" "$TARGET/waf-fp/custom-ct/abc/multipart"
