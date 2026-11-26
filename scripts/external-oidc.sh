#!/usr/bin/env bash
# Opt-in run of steelwake-oidc against a real provider: Dex (official image) with its mock connector, in Docker, on loopback.
set -eu
cd "$(dirname "$0")/.."
name=steelwake-dex
docker rm -f "$name" >/dev/null 2>&1 || true
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
cfg="$(mktemp -d)"
cat > "$cfg/dex.yaml" <<'YAML'
issuer: http://127.0.0.1:5556/dex
storage: { type: memory }
web: { http: 0.0.0.0:5556 }
oauth2: { skipApprovalScreen: true }
staticClients:
  - id: steelwake-test
    name: steelwake-test
    secret: steelwake-test-secret
    redirectURIs: ["http://127.0.0.1:9/callback"]
connectors:
  - type: mockCallback
    id: mock
    name: Mock
YAML
docker run -d --name "$name" -p 127.0.0.1:5556:5556 -v "$cfg":/etc/dex:ro ghcr.io/dexidp/dex:latest dex serve /etc/dex/dex.yaml >/dev/null
for i in $(seq 1 60); do curl -sf http://127.0.0.1:5556/dex/.well-known/openid-configuration >/dev/null && break; sleep 1; done
docker run --rm --network "container:$name" -v "$PWD":/work -v steelwake-cache:/cache \
  -e STEELWAKE_EXTERNAL_OIDC_ISSUER=http://127.0.0.1:5556/dex -e STEELWAKE_EXTERNAL_OIDC_CLIENT_ID=steelwake-test \
  -e STEELWAKE_EXTERNAL_OIDC_CLIENT_SECRET=steelwake-test-secret -e STEELWAKE_EXTERNAL_OIDC_REDIRECT_URI=http://127.0.0.1:9/callback \
  -e STEELWAKE_EXTERNAL_OIDC_EXPECT_EMAIL=kilgore@kilgore.trout \
  steelwake-linux-gate cargo test -p steelwake-oidc --test external_provider --locked -- --ignored --nocapture
