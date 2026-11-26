#!/usr/bin/env bash
# Opt-in conformance run of steelwake-storage against real S3 implementations other than rclone: SeaweedFS and Garage (official
# Docker images; MinIO no longer publishes community images). Needs Docker. Everything runs on loopback and is removed afterwards.
#   scripts/external-s3.sh seaweedfs | garage | rustfs
set -eu
cd "$(dirname "$0")/.."
which_impl="${1:-seaweedfs}"
name="steelwake-s3-$which_impl"
ACCESS=steelwakeaccesskey1234 SECRET=steelwakesecretkey1234567890abcdefghij BUCKET=steelwake-conformance
docker rm -f "$name" >/dev/null 2>&1 || true
trap 'docker rm -f "$name" >/dev/null 2>&1 || true; docker volume rm -f "$name-data" >/dev/null 2>&1 || true' EXIT

case "$which_impl" in
  seaweedfs)
    image=chrislusf/seaweedfs:latest
    cfg="$(mktemp -d)"; cat > "$cfg/s3.json" <<JSON
{"identities":[{"name":"steelwake","credentials":[{"accessKey":"$ACCESS","secretKey":"$SECRET"}],"actions":["Admin","Read","Write","List","Tagging"]}]}
JSON
    docker run -d --name "$name" -p 127.0.0.1:18333:8333 -v "$cfg":/etc/seaweedfs:ro "$image" \
      server -s3 -s3.config=/etc/seaweedfs/s3.json -dir=/data >/dev/null
    port=18333 ;;
  rustfs)
    image=rustfs/rustfs:latest
    docker volume rm -f "$name-data" >/dev/null 2>&1 || true
    docker run -d --name "$name" -p 127.0.0.1:19000:9000 -v "$name-data":/data \
      -e RUSTFS_ACCESS_KEY="$ACCESS" -e RUSTFS_SECRET_KEY="$SECRET" "$image" /data >/dev/null
    port=19000 ;;
  garage)
    image=dxflrs/garage:v2.0.0
    cfg="$(mktemp -d)"; cat > "$cfg/garage.toml" <<TOML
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
    docker run -d --name "$name" -p 127.0.0.1:13900:3900 -v "$cfg/garage.toml":/etc/garage.toml:ro "$image" >/dev/null
    port=13900 ;;
  *) echo "unknown implementation $which_impl" >&2; exit 2 ;;
esac

echo "waiting for $which_impl ..."
for i in $(seq 1 60); do
  if curl -s -o /dev/null "http://127.0.0.1:$port/" ; then break; fi; sleep 1
done

if [ "$which_impl" = garage ]; then
  # Single-node layout, then the key and bucket (Garage's own admin CLI).
  g() { docker exec "$name" /garage "$@"; }
  node=$(g node id 2>/dev/null | head -1 | cut -d@ -f1)
  g layout assign -z dc1 -c 1G "$node" >/dev/null
  g layout apply --version 1 >/dev/null
  g bucket create "$BUCKET" >/dev/null
  g key import --yes -n steelwake "GK$(printf '%s' "$ACCESS" | od -An -tx1 | tr -d ' \n' | head -c 24)" "$(printf '%s' "$SECRET" | od -An -tx1 | tr -d ' \n' | head -c 64)" >/dev/null 2>&1 || true
  key_id=$(g key list | awk 'NR>1 {print $1; exit}')
  g bucket allow --read --write --owner "$BUCKET" --key "$key_id" >/dev/null
  ACCESS=$key_id
  SECRET=$(g key info "$key_id" --show-secret | awk '/Secret key/ {print $3}')
else
  # SeaweedFS creates buckets through the S3 API; use rclone from the Linux gate image (SigV4, path style).
  docker run --rm --network "container:$name" --entrypoint sh steelwake-linux-gate -c \
    "RCLONE_CONFIG_X_TYPE=s3 RCLONE_CONFIG_X_PROVIDER=Other RCLONE_CONFIG_X_ACCESS_KEY_ID=$ACCESS RCLONE_CONFIG_X_SECRET_ACCESS_KEY=$SECRET RCLONE_CONFIG_X_ENDPOINT=http://127.0.0.1:$([ "$which_impl" = rustfs ] && echo 9000 || echo 8333) rclone mkdir x:$BUCKET"
fi

# Run the test inside the Linux image, in the service's network namespace so that 127.0.0.1 is the service (the adapter
# accepts plain HTTP only for loopback).
case "$which_impl" in garage) internal=3900 ;; rustfs) internal=9000 ;; *) internal=8333 ;; esac
docker run --rm --network "container:$name" -v "$PWD":/work -v steelwake-cache:/cache \
  -e STEELWAKE_EXTERNAL_S3_ENDPOINT="http://127.0.0.1:$internal" -e STEELWAKE_EXTERNAL_S3_BUCKET="$BUCKET" \
  -e STEELWAKE_EXTERNAL_S3_ACCESS_KEY="$ACCESS" -e STEELWAKE_EXTERNAL_S3_SECRET_KEY="$SECRET" \
  -e STEELWAKE_EXTERNAL_S3_LABEL="$which_impl" -e STEELWAKE_EXTERNAL_S3_REGION="${REGION:-$([ "$which_impl" = garage ] && echo garage || echo us-east-1)}" \
  steelwake-linux-gate cargo test -p steelwake-storage --test external_s3 --locked -- --ignored --nocapture
