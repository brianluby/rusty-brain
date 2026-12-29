#!/usr/bin/env bash
# Offline tests for scripts/publish-release.sh against a mocked `gh`.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT
SCRIPT="$ROOT/scripts/publish-release.sh"
UPLOAD='https://uploads.github.com/repos/o/r/releases/7/assets?name='

mkdir -p "$WORKDIR/bin" "$WORKDIR/dist"
cat > "$WORKDIR/bin/gh" <<'MOCK'
#!/usr/bin/env bash
# Records every call; serves fixtures only for the exact expected requests.
printf '%s\n' "$*" >> "$MOCK_DIR/calls"
case "$*" in
  *--clobber*) echo "mock: --clobber is forbidden" >&2; exit 97 ;;
  "api --paginate --slurp repos/o/r/releases?per_page=100")
    if [ -n "${MOCK_LOOKUP_FAIL:-}" ]; then echo "$MOCK_LOOKUP_FAIL" >&2; exit 1; fi
    printf '%s' "$MOCK_RELEASES" ;;
  "api repos/o/r/commits/tags/v1.2.3 --jq .sha")
    if [ -n "${MOCK_TAG_FAIL:-}" ]; then echo "$MOCK_TAG_FAIL" >&2; exit 1; fi
    echo "${MOCK_COMMIT:-$GITHUB_SHA}" ;;
  "api --method POST repos/o/r/releases -f tag_name=v1.2.3 -F draft=true -F generate_release_notes=true")
    echo '{"id":7,"tag_name":"v1.2.3","draft":true,"upload_url":"https://uploads.github.com/repos/o/r/releases/7/assets{?name,label}"}' ;;
  "api --method PATCH repos/o/r/releases/7 -F draft=false")
    echo '{"id":7,"tag_name":"v1.2.3","draft":false}' ;;
  "api --paginate --slurp repos/o/r/releases/7/assets?per_page=100")
    printf '%s' "$MOCK_ASSETS" ;;
  "api --method POST -H Content-Type: application/octet-stream --input "*" https://uploads.github.com/repos/o/r/releases/7/assets?name="*)
    if [ -n "${MOCK_WRITE_FAIL:-}" ]; then echo "$MOCK_WRITE_FAIL" >&2; exit 1; fi
    if [ -n "${MOCK_UPLOAD:-}" ]; then echo "$MOCK_UPLOAD"; exit 0; fi
    file="$7"
    printf '{"name":"%s","state":"uploaded","digest":"sha256:%s"}\n' \
      "${file##*/}" "$(sha256sum < "$file" | cut -d' ' -f1)" ;;
  *) echo "mock: unexpected gh call: $*" >&2; exit 98 ;;
esac
MOCK
chmod +x "$WORKDIR/bin/gh"
export PATH="$WORKDIR/bin:$PATH" MOCK_DIR="$WORKDIR"
export GITHUB_SHA=1111111111111111111111111111111111111111

printf 'a' > "$WORKDIR/dist/a.tar.gz"
printf 'b' > "$WORKDIR/dist/b.tar.gz"
printf 'sums' > "$WORKDIR/dist/SHA256SUMS"
digest() { echo "sha256:$(sha256sum "$WORKDIR/dist/$1" | cut -d' ' -f1)"; }
A="$(digest a.tar.gz)" B="$(digest b.tar.gz)" S="$(digest SHA256SUMS)"
OTHER="sha256:$(printf x | sha256sum | cut -d' ' -f1)"

run() {
  : > "$WORKDIR/calls"
  (cd "$WORKDIR" && "$SCRIPT" --repo o/r --tag v1.2.3 dist/a.tar.gz dist/b.tar.gz dist/SHA256SUMS) \
    > "$WORKDIR/out" 2>&1
}
fail() { echo "FAIL: $1" >&2; cat "$WORKDIR/out" "$WORKDIR/calls" >&2; exit 1; }
expect_ok() { run || fail "$1: expected success"; }
expect_err() {
  if run; then fail "$1: expected failure"; fi
  grep -qF "$2" "$WORKDIR/out" || fail "$1: wrong failure reason"
}
expect_calls() { # exact, ordered gh call sequence
  label="$1"; shift
  printf '%s\n' "$@" | diff - "$WORKDIR/calls" >/dev/null || fail "$label: unexpected gh call sequence"
}
expect_no_writes() {
  if grep -qE '^release |--method' "$WORKDIR/calls"; then fail "$1: unexpected write"; fi
}
LIST='api --paginate --slurp repos/o/r/releases?per_page=100'
TAG='api repos/o/r/commits/tags/v1.2.3 --jq .sha'
CREATE='api --method POST repos/o/r/releases -f tag_name=v1.2.3 -F draft=true -F generate_release_notes=true'
PUBLISH='api --method PATCH repos/o/r/releases/7 -F draft=false'
ASSETS='api --paginate --slurp repos/o/r/releases/7/assets?per_page=100'
put() { echo "api --method POST -H Content-Type: application/octet-stream --input dist/$1 ${UPLOAD}$1"; }
# Pages of releases; the target tag can sit on any page.
releases() { export MOCK_RELEASES="[[{\"id\":1,\"tag_name\":\"v1.2.2\",\"draft\":false}],[$1]]"; }
assets() { export MOCK_ASSETS="[[$1]]"; }
asset() { printf '{"name":"%s","state":"%s","digest":%s}' "$1" "$2" "$3"; }
U='"upload_url":"https://uploads.github.com/repos/o/r/releases/7/assets{?name,label}"'
EXISTING="{\"id\":7,\"tag_name\":\"v1.2.3\",\"draft\":false,$U}"

# A delayed job must not publish the old build after a failed tag was replaced.
for prior in '' "$EXISTING"; do
  releases "$prior"
  assets ''
  MOCK_COMMIT=2222222222222222222222222222222222222222 expect_err moved-tag 'no longer points to'
  expect_no_writes moved-tag
done

# 1. Verify uploads before publishing a new draft. Never publish an existing one.
releases '{"id":2,"tag_name":"v1.0.0","draft":false}'
expect_ok missing-release
expect_calls missing-release "$LIST" "$TAG" "$CREATE" \
  "$(put a.tar.gz)" "$(put b.tar.gz)" "$(put SHA256SUMS)" "$TAG" "$PUBLISH"
for bad in "$(asset wrong.tar.gz uploaded "\"$A\"")" "$(asset a.tar.gz starter "\"$A\"")" \
           "$(asset a.tar.gz uploaded null)" "$(asset a.tar.gz uploaded "\"$OTHER\"")"; do
  MOCK_UPLOAD="$bad" expect_err bad-upload 'could not verify upload'
  expect_calls bad-upload "$LIST" "$TAG" "$CREATE" "$(put a.tar.gz)"
done

# 2. Lookup failures (auth, permission, network) are never treated as a missing release.
for err in 'HTTP 401: Bad credentials' 'HTTP 403: Resource not accessible by integration' 'error connecting to api.github.com'; do
  MOCK_LOOKUP_FAIL="$err" expect_err "lookup-failure ($err)" "could not look up releases"
  expect_calls lookup-failure "$LIST"
done

# 3. Successful but malformed or wrong-shaped listings are never treated as "no release".
for bad in '' '{}' '[]' '[{}]' 'null' '[[{}]]' '[[null]]' '[[{"tag_name":""}]]'; do
  MOCK_RELEASES="$bad" expect_err "malformed-listing ($bad)" "unexpected release listing"
  expect_no_writes malformed-listing
done

# An unknown publication state must not be treated as a published release.
for field in '' '"draft":null,' '"draft":"false",' '"draft":0,'; do
  releases "{\"id\":7,\"tag_name\":\"v1.2.3\",${field}$U}"
  assets ''
  expect_err invalid-draft 'invalid draft status'
  expect_no_writes invalid-draft
done

# 4. Existing release with every asset already published identically: read-only no-op.
releases "$EXISTING"
assets "$(asset a.tar.gz uploaded "\"$A\""),$(asset b.tar.gz uploaded "\"$B\""),$(asset SHA256SUMS uploaded "\"$S\"")"
expect_ok all-present
expect_calls all-present "$LIST" "$TAG" "$ASSETS"

# 5. The tag must still exist for an existing (possibly draft) release; any lookup error fails closed.
for err in 'HTTP 404: Not Found' 'HTTP 401: Bad credentials'; do
  MOCK_TAG_FAIL="$err" expect_err "tag-missing ($err)" "could not verify tag v1.2.3"
  expect_calls tag-missing "$LIST" "$TAG"
done

# 6. Recover missing assets but never signal publication of a pre-existing draft.
releases "{\"id\":7,\"tag_name\":\"v1.2.3\",\"draft\":true,$U}"
manual='draft v1.2.3 (release 7) remains unpublished'
assets "$(asset a.tar.gz uploaded "\"$A\""),$(asset b.tar.gz uploaded "\"$B\""),$(asset SHA256SUMS uploaded "\"$S\"")"
expect_err complete-draft "$manual"
expect_calls complete-draft "$LIST" "$TAG" "$ASSETS"
assets "$(asset a.tar.gz uploaded "\"$A\""),$(asset unrelated.txt uploaded "\"$OTHER\"")"
expect_err partial "$manual"
expect_calls partial "$LIST" "$TAG" "$ASSETS" "$(put b.tar.gz)" "$(put SHA256SUMS)"
releases "{\"id\":7,\"tag_name\":\"v1.2.3\",\"draft\":false,\"prerelease\":true,$U}"
expect_ok prerelease
expect_calls prerelease "$LIST" "$TAG" "$ASSETS" "$(put b.tar.gz)" "$(put SHA256SUMS)"

# GNU sha256sum escapes backslashes in paths. Check both an existing and a new asset.
releases "$EXISTING"
assets "$(asset a.tar.gz uploaded "\"$A\"")"
cp -R "$WORKDIR/dist" "$WORKDIR/stage\\local"
: > "$WORKDIR/calls"
(cd "$WORKDIR" && "$SCRIPT" --repo o/r --tag v1.2.3 'stage\local/a.tar.gz' 'stage\local/b.tar.gz') \
  > "$WORKDIR/out" 2>&1 || fail escaped-path
expect_calls escaped-path "$LIST" "$TAG" "$ASSETS" \
  "api --method POST -H Content-Type: application/octet-stream --input stage\\local/b.tar.gz ${UPLOAD}b.tar.gz"

# 7. Same-name asset with different content, even after a missing one: fail before any write.
releases "$EXISTING"
assets "$(asset SHA256SUMS uploaded "\"$OTHER\"")"
expect_err later-conflict "SHA256SUMS already exists with different content"
expect_calls later-conflict "$LIST" "$TAG" "$ASSETS"

# 8. Incomplete (starter) or unverifiable assets: fail rather than delete or overwrite.
assets "$(asset a.tar.gz starter "\"$A\"")"
expect_err starter "a.tar.gz is in state starter"
expect_no_writes starter
assets "$(asset a.tar.gz uploaded null)"
expect_err no-digest "a.tar.gz has no digest"
expect_no_writes no-digest
for bad in '' '{}' '[]' '[[{}]]' '[[null]]'; do
  MOCK_ASSETS="$bad" expect_err "malformed-assets ($bad)" "unexpected asset listing"
  expect_no_writes malformed-assets
done

# 9. An upload URL for another host, repository or release is never used.
for url in https://example.invalid/repos/o/r/releases/7/assets https://uploads.github.com/repos/x/y/releases/7/assets \
           https://uploads.github.com/repos/o/r/releases/8/assets; do
  releases "{\"id\":7,\"tag_name\":\"v1.2.3\",\"draft\":false,\"upload_url\":\"$url{?name,label}\"}"
  expect_err "foreign-upload-url ($url)" "no usable upload URL"
  expect_no_writes foreign-upload-url
done

# 9b. Ambiguous: more than one release claims the tag.
releases "{\"id\":7,\"tag_name\":\"v1.2.3\",\"draft\":true,$U},{\"id\":8,\"tag_name\":\"v1.2.3\",\"draft\":false,$U}"
expect_err ambiguous "2 releases match tag v1.2.3"
expect_calls ambiguous "$LIST"

# 9c. A digest conflict explains how to resume safely after a full rerun.
releases "$EXISTING"
assets "$(asset a.tar.gz uploaded "\"$OTHER\"")"
expect_err rerun-hint "Re-run failed jobs"

# 10. Upload failure (including a concurrent same-name upload) stops at the first failed write.
releases "$EXISTING"
assets ''
MOCK_WRITE_FAIL='HTTP 422: Validation Failed (already_exists)' expect_err upload-failure "already_exists"
expect_calls upload-failure "$LIST" "$TAG" "$ASSETS" "$(put a.tar.gz)"

# 11. Option-like file names are never forwarded to gh as options.
releases ''
: > "$WORKDIR/calls"
(cd "$WORKDIR" && "$SCRIPT" --repo o/r --tag v1.2.3 dist/a.tar.gz) > "$WORKDIR/out" 2>&1 || fail "option-like: create failed"
expect_calls option-like "$LIST" "$TAG" "$CREATE" "$(put a.tar.gz)" "$TAG" "$PUBLISH"
printf 'x' > "$WORKDIR/--clobber.tar.gz"
if (cd "$WORKDIR" && "$SCRIPT" --repo o/r --tag v1.2.3 -- --clobber.tar.gz) > "$WORKDIR/out" 2>&1; then
  fail "option-like: a leading-dash file name must be rejected"
fi
grep -qF 'must not start with -' "$WORKDIR/out" || fail "option-like: wrong failure reason"
# gh release create reads FILE#LABEL as a different file plus a label.
printf 'x' > "$WORKDIR/dist/a.tar.gz#label"
: > "$WORKDIR/calls"
if (cd "$WORKDIR" && "$SCRIPT" --repo o/r --tag v1.2.3 'dist/a.tar.gz#label') > "$WORKDIR/out" 2>&1; then
  fail "hash-name: a path containing # must be rejected"
fi
grep -qF 'must not contain #' "$WORKDIR/out" || fail "hash-name: wrong failure reason"
[ ! -s "$WORKDIR/calls" ] || fail "hash-name: gh must not be called"

echo "PASS: publish-release self-test"
