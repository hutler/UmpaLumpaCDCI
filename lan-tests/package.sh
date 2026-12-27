#!/usr/bin/env bash
set -euo pipefail
umask 077
dst="$RUNNER_TEMP/smelter-lan"
key="$RUNNER_TEMP/disposable-smelter-signing.key"
trap 'rm -f -- "$key"' EXIT
mkdir -p "$dst/package" "$dst/runtime" "$dst/sdk/examples/oidc" "$dst/sdk/examples/adapter" "$dst/sdk/adapters/smelter" "$dst/sdk/node_modules"
cp -R lan-kit/. "$dst/"
chmod 755 "$dst/bin/smelter-lan"
cp LICENSE "$dst/"
cp target/debug/{smelter,smelter-agent,smelter-game,smelter-setup} "$dst/package/"
strip --strip-debug "$dst"/package/*
node scripts/sign-release.mjs keygen "$key" | awk '/^Ed25519 public key / {print $4}' > "$dst/public.key"
grep -Eq '^[0-9a-f]{64}$' "$dst/public.key"
node scripts/sign-release.mjs sign-m10 "$key" "$dst/package"
cp "$(command -v node)" "$dst/runtime/node"
cp "$(dirname "$(command -v node)")/../LICENSE" "$dst/runtime/LICENSE.node"
cp ../psina/LICENSE "$dst/sdk/LICENSE.psina"
cp ../psina/examples/oidc/client.mjs "$dst/sdk/examples/oidc/"
cp ../psina/examples/adapter/{client,transport,local,store}.mjs "$dst/sdk/examples/adapter/"
cp ../psina/adapters/smelter/bridge.mjs "$dst/sdk/adapters/smelter/"
cp -R ../psina/node_modules/jose "$dst/sdk/node_modules/"
cp docs/integrations/{m10-host.md,m10-contract.md,m10-examples.json} "$dst/"
echo d032ffc1b9bbb43c33848447c5c98f19676bfa7c > "$dst/SOURCE"
{
  echo "Smelter $(cat "$dst/SOURCE")"
  echo "Packaging $GITHUB_SHA"
  echo "PSina SDK $(git -C ../psina rev-parse HEAD)"
  echo "Node $(node --version)"
  echo "Ubuntu 24.04 x86_64"
} > "$dst/VERSIONS"
(cd "$dst" && find . -type f ! -name SHA256SUMS -print0 | sort -z | xargs -0 sha256sum > SHA256SUMS)
"$dst/bin/smelter-lan" verify
tar -C "$RUNNER_TEMP" -czf "$RUNNER_TEMP/smelter-m10-ubuntu24-x64.tar.gz" smelter-lan
sha256sum "$RUNNER_TEMP/smelter-m10-ubuntu24-x64.tar.gz"
mkdir "$RUNNER_TEMP/extracted"
tar -C "$RUNNER_TEMP/extracted" -xzf "$RUNNER_TEMP/smelter-m10-ubuntu24-x64.tar.gz"
"$RUNNER_TEMP/extracted/smelter-lan/bin/smelter-lan" verify
