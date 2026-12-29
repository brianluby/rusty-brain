#!/usr/bin/env bash
# Publish release assets idempotently and without ever replacing or deleting
# anything that is already on GitHub.
#
#   scripts/publish-release.sh --repo OWNER/REPO --tag vX.Y.Z FILE...
#
# - New release: create a draft with notes, verify uploads, then publish it.
# - GITHUB_SHA must match the commit behind the tag, including on retries.
# - Existing release (draft or published): the tag must still exist; metadata,
#   notes, prerelease and draft status are left untouched; only assets missing
#   by name are uploaded, to that exact release ID. A recovered draft exits
#   nonzero because it still needs manual publication.
# - A same-name asset is accepted only when its GitHub sha256 digest matches
#   the local file; any mismatch, incomplete upload or missing digest fails
#   before anything is written.
# - Any lookup failure (auth, permission, network, API) or unexpected response
#   fails the run; only a well-formed listing without the tag counts as a
#   missing release.
set -euo pipefail

die() { echo "publish-release: $*" >&2; exit 1; }

repo="" tag=""
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo="${2:?}"; shift 2 ;;
    --tag) tag="${2:?}"; shift 2 ;;
    --) shift; break ;;
    -*) die "unknown option $1" ;;
    *) break ;;
  esac
done
[ -n "$repo" ] && [ -n "$tag" ] && [ $# -gt 0 ] || die "usage: --repo OWNER/REPO --tag TAG FILE..."
for f in "$@"; do
  case "$f" in
    -*) die "artifact path $f must not start with - (it could be read as an option or stdin)" ;;
    *'#'*) die "artifact path $f must not contain # (gh reads FILE#LABEL as a different file)" ;;
  esac
  [ -f "$f" ] || die "missing artifact $f"
done
dupes="$(for f in "$@"; do basename -- "$f"; done | sort | uniq -d)"
[ -z "$dupes" ] || die "duplicate asset names: $dupes"

# `gh api --paginate --slurp` yields one array per page; anything else is not a listing.
PAGES='type == "array" and length > 0 and all(.[]; type == "array")'
# Every entry must carry the identifying field, or a junk entry would read as "absent".
entries() { echo "$PAGES and all(.[][]; type == \"object\" and (.$1 | type == \"string\" and length > 0))"; }

# Drafts are listed too (contents: write), so a prepared draft is found by tag.
releases="$(gh api --paginate --slurp "repos/$repo/releases?per_page=100")" \
  || die "could not look up releases for $repo; refusing to guess whether $tag exists"
matches="$(jq -ce --arg tag "$tag" "if $(entries tag_name) then [.[][] | select(.tag_name == \$tag)] else error end" \
  <<<"$releases" 2>/dev/null)" || die "unexpected release listing for $repo"
count="$(jq length <<<"$matches")"

verify_tag() {
  local commit
  commit="$(gh api "repos/$repo/commits/tags/$tag" --jq .sha)" || die "could not verify tag $tag exists in $repo"
  [[ "$commit" =~ ^[0-9a-f]{40}$ && "$commit" == "${GITHUB_SHA:?missing workflow commit}" ]] \
    || die "tag $tag no longer points to the tested commit"
}
[ "$count" -le 1 ] || die "$count releases match tag $tag; resolve manually"
verify_tag
if [ "$count" = 0 ]; then
  draft="$(gh api --method POST "repos/$repo/releases" -f tag_name="$tag" -F draft=true -F generate_release_notes=true)"
  matches="$(jq -ce --arg tag "$tag" 'select(.tag_name == $tag and .draft == true) | [.]' <<<"$draft")" \
    || die "could not verify new draft for $tag"
fi

is_draft="$(jq -r '.[0].draft | if type == "boolean" then . else error("expected boolean") end' <<<"$matches" 2>/dev/null)" \
  || die "invalid draft status for $tag; refusing to upload"
release_id="$(jq -r '.[0].id' <<<"$matches")"
upload_url="$(jq -r '.[0].upload_url // "" | sub("\\{.*$"; "")' <<<"$matches")"
case "$release_id" in ''|*[!0-9]*) die "release for $tag has no valid id" ;; esac
case "$upload_url" in
  "https://uploads.github.com/repos/$repo/releases/$release_id/assets") ;;
  *) die "release $release_id has no usable upload URL" ;;
esac
assets='[[]]'
if [ "$count" = 1 ]; then
  assets="$(gh api --paginate --slurp "repos/$repo/releases/$release_id/assets?per_page=100")" \
    || die "could not list assets of release $release_id"
  jq -e "$(entries name)" <<<"$assets" >/dev/null 2>&1 || die "unexpected asset listing for release $release_id"
fi

missing=()
for f in "$@"; do
  name="$(basename -- "$f")"
  existing="$(jq -c --arg n "$name" '[.[][] | select(.name == $n)][0] // empty' <<<"$assets")"
  if [ -z "$existing" ]; then missing+=("$f"); continue; fi
  state="$(jq -r .state <<<"$existing")"
  [ "$state" = uploaded ] || die "$name is in state $state on release $tag; inspect it manually"
  remote="$(jq -r '.digest // empty' <<<"$existing")"
  [ -n "$remote" ] || die "$name has no digest on release $tag; cannot prove it matches"
  local_digest="sha256:$(sha256sum < "$f" | cut -d' ' -f1)"
  # Rebuilt archives are not byte-reproducible, so a full workflow rerun conflicts with what was published.
  [ "$remote" = "$local_digest" ] || die "$name already exists with different content on release $tag. \
If this is a rerun, use 'Re-run failed jobs' so the original build artifacts are published; never replace a published asset."
  echo "Keeping $name (digest matches)."
done

if [ ${#missing[@]} -gt 0 ]; then
  echo "Uploading ${#missing[@]} missing asset(s) to release $tag (id $release_id)."
  for f in "${missing[@]}"; do
    name="$(basename -- "$f")"
    encoded="$(jq -rn --arg n "$name" '$n | @uri')"
    local_digest="sha256:$(sha256sum < "$f" | cut -d' ' -f1)"
    # POST to the inspected release ID never replaces: a same-name asset (e.g. a concurrent upload) is a 422.
    uploaded="$(gh api --method POST -H "Content-Type: application/octet-stream" --input "$f" \
      "$upload_url?name=$encoded")" || die "upload of $f to release $release_id failed"
    jq -e --arg name "$name" --arg digest "$local_digest" \
      '.name == $name and .state == "uploaded" and .digest == $digest' <<<"$uploaded" >/dev/null \
      || die "could not verify upload of $name"
  done
fi

# Only the invocation that created this draft may publish it.
if [ "$count" = 0 ]; then
  verify_tag
  gh api --method PATCH "repos/$repo/releases/$release_id" -F draft=false | \
    jq -e --arg tag "$tag" --argjson id "$release_id" '.id == $id and .tag_name == $tag and .draft == false' >/dev/null \
    || die "could not confirm publication of release $release_id"
elif [ "$is_draft" = true ]; then
  die "draft $tag (release $release_id) remains unpublished; verify the archives, checksums and attestations, then publish manually."
fi
