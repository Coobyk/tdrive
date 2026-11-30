#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: packaging/sign-update-manifest.sh \
  --version VERSION --tag TAG --artifacts-dir DIR --out PATH --tool PATH \
  --base-url URL [--changelog-url URL]

Reads the raw 32-byte Ed25519 signing seed (lowercase hex) from
TDRIVE_UPDATE_SIGNING_KEY. TDRIVE_UPDATE_NEXT_PUBLIC_KEY may optionally contain
the next rotation public key. TDRIVE_UPDATE_MIN_VERSION and
TDRIVE_UPDATE_MANDATORY=true are also honored.
USAGE
  exit 2
}

version=""
tag=""
artifacts_dir=""
out=""
tool=""
base_url=""
changelog_url=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version) version="${2:?missing --version value}"; shift 2 ;;
    --tag) tag="${2:?missing --tag value}"; shift 2 ;;
    --artifacts-dir) artifacts_dir="${2:?missing --artifacts-dir value}"; shift 2 ;;
    --out) out="${2:?missing --out value}"; shift 2 ;;
    --tool) tool="${2:?missing --tool value}"; shift 2 ;;
    --base-url) base_url="${2:?missing --base-url value}"; shift 2 ;;
    --changelog-url) changelog_url="${2:?missing --changelog-url value}"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done

[ -n "$version" ] && [ -n "$tag" ] && [ -n "$artifacts_dir" ] && [ -n "$out" ] && [ -n "$tool" ] && [ -n "$base_url" ] || usage

if [ -z "${TDRIVE_UPDATE_SIGNING_KEY:-}" ]; then
  echo "TDRIVE_UPDATE_SIGNING_KEY is not configured; refusing to produce an unsigned update manifest" >&2
  exit 1
fi
if [ ! -x "$tool" ]; then
  echo "update manifest signing tool is not executable: $tool" >&2
  exit 1
fi

artifact_args=()
shopt -s nullglob
for artifact in "$artifacts_dir"/tdrive-*; do
  [ -f "$artifact" ] || continue
  name="$(basename "$artifact")"
  case "$name" in
    tdrive-update-manifest.json|tdrive-update-manifest-*)
      continue
      ;;
  esac
  artifact_args+=(--artifact "$artifact")
done

if [ "${#artifact_args[@]}" -eq 0 ]; then
  echo "no tdrive-* release artifacts found in $artifacts_dir" >&2
  exit 1
fi

cmd=(
  "$tool" sign
  --version "$version"
  --tag "$tag"
  --base-url "$base_url"
  --out "$out"
  "${artifact_args[@]}"
)

if [ -n "$changelog_url" ]; then
  cmd+=(--changelog-url "$changelog_url")
fi
if [ -n "${TDRIVE_UPDATE_MIN_VERSION:-}" ]; then
  cmd+=(--min-version "$TDRIVE_UPDATE_MIN_VERSION")
fi
if [ "${TDRIVE_UPDATE_MANDATORY:-false}" = "true" ]; then
  cmd+=(--mandatory)
fi
if [ -n "${TDRIVE_UPDATE_NEXT_PUBLIC_KEY:-}" ]; then
  cmd+=(--next-public-key "$TDRIVE_UPDATE_NEXT_PUBLIC_KEY")
fi

"${cmd[@]}"
