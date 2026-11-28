#!/usr/bin/env bash
# Publish the crates to crates.io: agent-sessions-core first, then the
# agent-sessions CLI that depends on it.
#
#   scripts/cargo-publish.sh            # publish (local: ~/.cargo/credentials.toml)
#   scripts/cargo-publish.sh --dry-run  # package + verify build, upload nothing
#
# Re-running is safe: if a version is already on the registry it is skipped,
# so a failed or repeated release does not turn into an error. The CLI publish
# also retries while crates.io's index catches up with the just-published core
# crate.
#
# In CI this runs with crates.io trusted publishing (OIDC): the job exchanges
# the workflow's OIDC token for a 30-minute token and puts it in
# CARGO_REGISTRY_TOKEN; see npm/README.md.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

dry_run=false
for arg in "$@"; do
  case "$arg" in
    --dry-run) dry_run=true ;;
    *)
      echo "unknown argument: $arg" >&2
      exit 2
      ;;
  esac
done

# The release version lives in [workspace.package]; every crate inherits it.
version=$(awk '
  /^\[workspace.package\]/ { p = 1; next }
  /^\[/                     { p = 0 }
  p && /^version[[:space:]]*=/ {
    v = $0; sub(/.*=[[:space:]]*"/, "", v); sub(/".*/, "", v)
  }
  END { print v }
' Cargo.toml)

if [ -z "${version:-}" ]; then
  echo "cannot read the version from Cargo.toml" >&2
  exit 1
fi

# The CLI pins the core crate by version (crates.io cannot resolve a bare path
# dependency). A version bump that misses this line would publish a CLI whose
# dependency is stale or missing; fail here instead of shipping it.
core_req=$(sed -n 's/^agent-sessions-core = .*version = "\([^"]*\)".*/\1/p' crates/cli/Cargo.toml)
if [ "$core_req" != "$version" ]; then
  echo "crates/cli/Cargo.toml wants agent-sessions-core $core_req, workspace version is $version" >&2
  exit 1
fi

# On a tag build the tag is the release's name: v0.1.0 must publish 0.1.0.
# A mismatch would spend crate versions under a misleading git tag, and a
# published version can never be reused or removed.
if [ "${GITHUB_REF_TYPE:-}" = "tag" ] && [ -n "${GITHUB_REF_NAME:-}" ]; then
  if [ "v$version" != "$GITHUB_REF_NAME" ]; then
    echo "tag $GITHUB_REF_NAME does not match Cargo.toml version $version" >&2
    exit 1
  fi
fi

packages=(agent-sessions-core agent-sessions-cli)

# Best-effort registry probe: an unreachable registry (proxy, outage) must not
# block the publish attempt below.
published() {
  local status
  status=$(curl -sS -o /dev/null -w '%{http_code}' --connect-timeout 10 --max-time 30 \
    -H "User-Agent: agent-sessions release script (https://github.com/wusende/agent-sessions)" \
    "https://crates.io/api/v1/crates/$1/$2" 2>/dev/null) || status=000
  [ "$status" = "200" ]
}

if [ "$dry_run" = true ]; then
  echo "dry-run: agent-sessions-core@$version"
  cargo publish -p agent-sessions-core --dry-run --locked
  if published agent-sessions-core "$version"; then
    echo "dry-run: agent-sessions@$version"
    cargo publish -p agent-sessions-cli --dry-run --locked
  else
    # cargo resolves the CLI's registry dependency when packaging it, and core
    # is not on crates.io yet, so a dry run cannot package the CLI. Build it
    # instead; the real publish runs after core lands (with retries).
    echo "skip agent-sessions-cli publish dry-run: core $version is not on crates.io yet"
    cargo build -p agent-sessions-cli --locked
  fi
  exit 0
fi

for pkg in "${packages[@]}"; do
  if published "$pkg" "$version"; then
    echo "skip $pkg@$version (already published)"
    continue
  fi

  echo "publishing $pkg@$version"
  attempt=1
  while :; do
    set +e
    output=$(cargo publish -p "$pkg" --locked 2>&1)
    rc=$?
    set -e
    printf '%s\n' "$output"

    if [ "$rc" -eq 0 ]; then
      break
    fi

    # Race with a concurrent run, or a registry that answered 404 above but had
    # the version after all: already-published is a success here, not a failure.
    # cargo words this two ways ("already uploaded" from the upload endpoint,
    # "already exists on crates.io index" from the index check).
    if printf '%s' "$output" | grep -qiE 'already uploaded|already exists on crates\.io'; then
      echo "skip $pkg@$version (already published)"
      rc=0
      break
    fi

    # The dependent crate resolves its sibling against the registry index,
    # which lags the successful upload of the core crate by seconds.
    if printf '%s' "$output" | grep -qiE 'no matching package named|failed to select a version for the requirement'; then
      if [ "$attempt" -ge 8 ]; then
        break
      fi
      attempt=$((attempt + 1))
      echo "registry index has not caught up yet, retrying in 15s ($attempt/8)"
      sleep 15
      continue
    fi

    break
  done

  [ "$rc" -eq 0 ] || exit "$rc"
done
