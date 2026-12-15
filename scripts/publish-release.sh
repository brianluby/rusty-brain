#!/usr/bin/env bash
# Publish release assets idempotently and without ever replacing or deleting
# anything that is already on GitHub.
#
#   scripts/publish-release.sh --repo OWNER/REPO --tag vX.Y.Z FILE...
#
# - No release for the tag: `gh release create --verify-tag --generate-notes`.
# - Existing release (draft or published): metadata, notes, prerelease and
#   draft status are left untouched; only assets missing by name are uploaded.
# - A same-name asset is accepted only when its GitHub sha256 digest matches
#   the local file; any mismatch, incomplete upload or missing digest fails
#   before anything is written.
# - Any lookup failure (auth, permission, network, API) fails the run; only a
#   successful listing without the tag counts as a missing release.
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
for f in "$@"; do [ -f "$f" ] || die "missing artifact $f"; done
dupes="$(for f in "$@"; do basename -- "$f"; done | sort | uniq -d)"
[ -z "$dupes" ] || die "duplicate asset names: $dupes"

# Drafts are listed too (contents: write), so a prepared draft is found by tag.
releases="$(gh api --paginate --slurp "repos/$repo/releases?per_page=100")" \
  || die "could not look up releases for $repo; refusing to guess whether $tag exists"
ids="$(jq -r --arg tag "$tag" '[.[][] | select(.tag_name == $tag)] | map(.id) | .[]' <<<"$releases")" \
  || die "unexpected release listing for $repo"
count="$(grep -c . <<<"$ids" || true)"

if [ "$count" = 0 ]; then
  echo "No release for $tag; creating it."
  # gh creates a draft, uploads, then publishes; a concurrent creator makes this fail, and a rerun resumes below.
  exec gh release create "$tag" --repo "$repo" --verify-tag --generate-notes "$@"
fi
[ "$count" = 1 ] || die "$count releases match tag $tag; resolve manually"

release_id="$ids"
draft="$(jq -r --arg tag "$tag" '[.[][] | select(.tag_name == $tag)][0].draft' <<<"$releases")"
assets="$(gh api --paginate --slurp "repos/$repo/releases/$release_id/assets?per_page=100")" \
  || die "could not list assets of release $release_id"

missing=()
for f in "$@"; do
  name="$(basename -- "$f")"
  existing="$(jq -c --arg n "$name" '[.[][] | select(.name == $n)][0] // empty' <<<"$assets")" \
    || die "unexpected asset listing for release $release_id"
  if [ -z "$existing" ]; then missing+=("$f"); continue; fi
  state="$(jq -r .state <<<"$existing")"
  [ "$state" = uploaded ] || die "$name is in state $state on release $tag; inspect it manually"
  remote="$(jq -r '.digest // empty' <<<"$existing")"
  [ -n "$remote" ] || die "$name has no digest on release $tag; cannot prove it matches"
  local_digest="sha256:$(sha256sum -- "$f" | cut -d' ' -f1)"
  [ "$remote" = "$local_digest" ] || die "$name already exists with different content on release $tag"
  echo "Keeping $name (digest matches)."
done

[ "$draft" = true ] && echo "Release $tag is a draft; leaving its draft status unchanged."
if [ ${#missing[@]} -eq 0 ]; then
  echo "Release $tag already has every asset; nothing to publish."
  exit 0
fi
echo "Uploading ${#missing[@]} missing asset(s) to existing release $tag."
# No --clobber: a concurrent upload of the same name fails instead of replacing it.
gh release upload "$tag" --repo "$repo" "${missing[@]}"
