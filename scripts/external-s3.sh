#!/usr/bin/env bash
# Opt-in conformance run of steelwake-storage against S3 implementations other than the test suite's `rclone serve s3`.
#   scripts/external-s3.sh seaweedfs | garage | rustfs | versitygw | localstack
#     Needs Docker and rclone. The service listens on loopback only and is removed afterwards.
#   scripts/external-s3.sh aws
#     Amazon S3 itself. Set AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY (a long-lived key of a user that may only read, write and
#     delete in this bucket; the adapter takes no session token), AWS_REGION and STEELWAKE_EXTERNAL_S3_BUCKET (an existing, empty
#     test bucket). It transfers about 100 MB, which AWS may bill, and deletes its own objects; a failed run leaves them under
#     `conformance-*/`.
#   scripts/external-s3.sh r2
#     Cloudflare R2. Set R2_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY (an R2 API token with "Object Read & Write" on this
#     bucket only) and STEELWAKE_EXTERNAL_S3_BUCKET (an existing, empty test bucket). Same transfer and cleanup as `aws`, once.
set -eu
cd "$(dirname "$0")/.."
which_impl="${1:-seaweedfs}"
name="steelwake-s3-$which_impl"
ACCESS=steelwakeaccesskey1234 SECRET=steelwakesecretkey1234567890abcdefghij BUCKET=steelwake-conformance REGION="${REGION:-us-east-1}"

conformance() {
  STEELWAKE_EXTERNAL_S3_BUCKET="$BUCKET" STEELWAKE_EXTERNAL_S3_ACCESS_KEY="$ACCESS" STEELWAKE_EXTERNAL_S3_SECRET_KEY="$SECRET" \
    STEELWAKE_EXTERNAL_S3_LABEL="$which_impl" STEELWAKE_EXTERNAL_S3_REGION="$REGION" \
    cargo test -p steelwake-storage --test external_s3 --locked -- --ignored --nocapture
}

if [ "$which_impl" = aws ]; then
  ACCESS="${AWS_ACCESS_KEY_ID:?}" SECRET="${AWS_SECRET_ACCESS_KEY:?}" REGION="${AWS_REGION:?}" BUCKET="${STEELWAKE_EXTERNAL_S3_BUCKET:?}"
  export STEELWAKE_EXTERNAL_S3_ENDPOINT=aws
  echo "== path-style addresses"; STEELWAKE_EXTERNAL_S3_PATH_STYLE=true conformance
  echo "== virtual-hosted addresses"; STEELWAKE_EXTERNAL_S3_PATH_STYLE=false conformance
  exit 0
fi

if [ "$which_impl" = r2 ]; then
  ACCESS="${R2_ACCESS_KEY_ID:?}" SECRET="${R2_SECRET_ACCESS_KEY:?}" REGION=auto BUCKET="${STEELWAKE_EXTERNAL_S3_BUCKET:?}"
  export STEELWAKE_EXTERNAL_S3_ENDPOINT="https://${R2_ACCOUNT_ID:?}.r2.cloudflarestorage.com"
  conformance
  exit 0
fi

cfg="$(mktemp -d)"
remove() { docker rm -f "$name" >/dev/null 2>&1 || true; docker volume rm -f "$name-data" >/dev/null 2>&1 || true; }
remove
trap 'remove; rm -rf "$cfg"' EXIT

case "$which_impl" in
  seaweedfs)
    port=18333
    cat > "$cfg/s3.json" <<JSON
{"identities":[{"name":"steelwake","credentials":[{"accessKey":"$ACCESS","secretKey":"$SECRET"}],"actions":["Admin","Read","Write","List","Tagging"]}]}
JSON
    docker run -d --name "$name" -p 127.0.0.1:$port:8333 -v "$cfg":/etc/seaweedfs:ro chrislusf/seaweedfs:latest \
      server -s3 -s3.config=/etc/seaweedfs/s3.json -dir=/data >/dev/null ;;
  rustfs)
    port=19000
    docker run -d --name "$name" -p 127.0.0.1:$port:9000 -v "$name-data":/data \
      -e RUSTFS_ACCESS_KEY="$ACCESS" -e RUSTFS_SECRET_KEY="$SECRET" rustfs/rustfs:latest /data >/dev/null ;;
  versitygw)
    port=17070
    docker run -d --name "$name" -p 127.0.0.1:$port:7070 -v "$name-data":/data \
      -e ROOT_ACCESS_KEY="$ACCESS" -e ROOT_SECRET_KEY="$SECRET" versity/versitygw:latest --port :7070 --region "$REGION" posix /data >/dev/null ;;
  localstack)
    # An emulator of AWS; this release starts without an account. It checks the signature of signed URLs only, and a refused
    # upload leaves the object unreadable (reproduced with curl), so both are reported as differences.
    port=14566 ACCESS=test SECRET=test
    export STEELWAKE_EXTERNAL_S3_EMULATOR=1
    docker run -d --name "$name" -p 127.0.0.1:$port:4566 -e SERVICES=s3 -e S3_SKIP_SIGNATURE_VALIDATION=0 localstack/localstack:4.14.0 >/dev/null ;;
  garage)
    port=13900 REGION=garage
    cat > "$cfg/garage.toml" <<TOML
metadata_dir = "/tmp/meta"
data_dir = "/tmp/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:3901"
rpc_secret = "$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
[s3_api]
s3_region = "garage"
api_bind_addr = "0.0.0.0:3900"
root_domain = ".s3.garage.localhost"
[admin]
api_bind_addr = "127.0.0.1:3903"
TOML
    docker run -d --name "$name" -p 127.0.0.1:$port:3900 -v "$cfg/garage.toml":/etc/garage.toml:ro dxflrs/garage:v2.0.0 >/dev/null ;;
  *) echo "unknown implementation $which_impl" >&2; exit 2 ;;
esac

if [ "$which_impl" = garage ]; then
  # Single-node layout, then the key and bucket (Garage's own admin CLI).
  g() { docker exec "$name" /garage "$@"; }
  for _ in $(seq 1 60); do g node id >/dev/null 2>&1 && break; sleep 1; done
  node=$(g node id 2>/dev/null | head -1 | cut -d@ -f1)
  g layout assign -z dc1 -c 1G "$node" >/dev/null
  g layout apply --version 1 >/dev/null
  g bucket create "$BUCKET" >/dev/null
  g key create steelwake >/dev/null
  g bucket allow --read --write --owner "$BUCKET" --key steelwake >/dev/null
  ACCESS=$(g key info steelwake --show-secret | awk '/Key ID/ {print $3}')
  SECRET=$(g key info steelwake --show-secret | awk '/Secret key/ {print $3}')
else
  # The others create buckets through the S3 API. This is also the readiness check: it needs a service that verifies the key.
  made=no
  for _ in $(seq 1 60); do
    if RCLONE_CONFIG_X_TYPE=s3 RCLONE_CONFIG_X_PROVIDER=Other RCLONE_CONFIG_X_ACCESS_KEY_ID="$ACCESS" \
      RCLONE_CONFIG_X_SECRET_ACCESS_KEY="$SECRET" RCLONE_CONFIG_X_ENDPOINT="http://127.0.0.1:$port" \
      rclone --config "" --retries 1 --low-level-retries 1 mkdir "x:$BUCKET" 2>"$cfg/rclone.log"; then made=yes; break; fi
    sleep 1
  done
  if [ "$made" = no ]; then cat "$cfg/rclone.log" >&2; docker logs "$name" 2>&1 | tail -20 >&2; exit 1; fi
fi

export STEELWAKE_EXTERNAL_S3_ENDPOINT="http://127.0.0.1:$port"
conformance
