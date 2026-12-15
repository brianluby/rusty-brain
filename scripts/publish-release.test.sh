#!/usr/bin/env bash
# Offline tests for scripts/publish-release.sh against a mocked `gh`.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT
SCRIPT="$ROOT/scripts/publish-release.sh"

mkdir -p "$WORKDIR/bin" "$WORKDIR/dist"
cat > "$WORKDIR/bin/gh" <<'MOCK'
#!/usr/bin/env bash
# Records every call; serves fixtures; fails like the real CLI on request.
printf '%s\n' "$*" >> "$MOCK_DIR/calls"
case "$*" in
  *--clobber*) echo "mock: --clobber is forbidden" >&2; exit 97 ;;
  "api --paginate --slurp repos/o/r/releases?per_page=100")
    if [ -n "${MOCK_LOOKUP_FAIL:-}" ]; then echo "$MOCK_LOOKUP_FAIL" >&2; exit 1; fi
    cat "$MOCK_DIR/releases.json" ;;
  "api --paginate --slurp repos/o/r/releases/"*"/assets?per_page=100")
    cat "$MOCK_DIR/assets.json" ;;
  "release create "*|"release upload "*)
    if [ -n "${MOCK_WRITE_FAIL:-}" ]; then echo "$MOCK_WRITE_FAIL" >&2; exit 1; fi ;;
  *) echo "mock: unexpected gh call: $*" >&2; exit 98 ;;
esac
MOCK
chmod +x "$WORKDIR/bin/gh"
export PATH="$WORKDIR/bin:$PATH" MOCK_DIR="$WORKDIR"

printf 'a' > "$WORKDIR/dist/a.tar.gz"
printf 'b' > "$WORKDIR/dist/b.tar.gz"
printf 'sums' > "$WORKDIR/dist/SHA256SUMS"
digest() { echo "sha256:$(sha256sum "$WORKDIR/dist/$1" | cut -d' ' -f1)"; }
A="$(digest a.tar.gz)"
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
expect_no_writes() {
  if grep -qE '^release (create|upload|edit|delete)|^api .*-X|^api .*--method' "$WORKDIR/calls"; then
    fail "$1: unexpected write"
  fi
}
# Pages of releases; the target tag can sit on any page.
releases() { printf '[[{"id":1,"tag_name":"v1.2.2","draft":false}],[%s]]\n' "$1" > "$WORKDIR/releases.json"; }
assets() { printf '[[%s]]\n' "$1" > "$WORKDIR/assets.json"; }
asset() { printf '{"name":"%s","state":"%s","digest":%s}' "$1" "$2" "$3"; }

# 1. Missing release: create it once, with tag verification and generated notes.
releases '{"id":2,"tag_name":"v1.0.0","draft":false}'
expect_ok missing-release
[ "$(grep -c . "$WORKDIR/calls")" = 2 ] || fail "missing-release: expected lookup + create only"
grep -qxF 'release create v1.2.3 --repo o/r --verify-tag --generate-notes dist/a.tar.gz dist/b.tar.gz dist/SHA256SUMS' \
  "$WORKDIR/calls" || fail "missing-release: create call"

# 2. Lookup failures (auth, permission, network) are never treated as a missing release.
for err in 'HTTP 401: Bad credentials' 'HTTP 403: Resource not accessible by integration' 'error connecting to api.github.com'; do
  MOCK_LOOKUP_FAIL="$err" expect_err "lookup-failure ($err)" "could not look up releases"
  expect_no_writes lookup-failure
done

# 3. Existing release with every asset already published identically: no-op.
releases '{"id":7,"tag_name":"v1.2.3","draft":false}'
assets "$(asset a.tar.gz uploaded "\"$A\""),$(asset b.tar.gz uploaded "\"$(digest b.tar.gz)\""),$(asset SHA256SUMS uploaded "\"$(digest SHA256SUMS)\"")"
expect_ok all-present
expect_no_writes all-present

# 4. Existing draft with partial publication: upload only what is missing; never edit or delete.
releases '{"id":7,"tag_name":"v1.2.3","draft":true}'
assets "$(asset a.tar.gz uploaded "\"$A\""),$(asset unrelated.txt uploaded "\"$OTHER\"")"
expect_ok partial
grep -qxF 'release upload v1.2.3 --repo o/r dist/b.tar.gz dist/SHA256SUMS' "$WORKDIR/calls" \
  || fail "partial: expected upload of missing assets only"
[ "$(grep -c '^release ' "$WORKDIR/calls")" = 1 ] || fail "partial: expected exactly one write"

# 5. Same-name asset with different content: fail before uploading anything.
assets "$(asset a.tar.gz uploaded "\"$OTHER\"")"
expect_err conflict "a.tar.gz already exists with different content"
expect_no_writes conflict

# 6. Incomplete (starter) or unverifiable assets: fail rather than delete or overwrite.
assets "$(asset a.tar.gz starter "\"$A\"")"
expect_err starter "a.tar.gz is in state starter"
expect_no_writes starter
assets "$(asset a.tar.gz uploaded null)"
expect_err no-digest "a.tar.gz has no digest"
expect_no_writes no-digest

# 7. Ambiguous: more than one release claims the tag.
releases '{"id":7,"tag_name":"v1.2.3","draft":true},{"id":8,"tag_name":"v1.2.3","draft":false}'
expect_err ambiguous "2 releases match tag v1.2.3"
expect_no_writes ambiguous

# 8. Upload failure surfaces as a failed run (rerun resumes from the digest check).
releases '{"id":7,"tag_name":"v1.2.3","draft":false}'
assets ''
MOCK_WRITE_FAIL='HTTP 502: Bad Gateway' expect_err upload-failure "HTTP 502"

echo "PASS: publish-release self-test"
