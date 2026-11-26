#!/usr/bin/env bash
# Regenerates the throwaway TLS fixtures in test-fixtures/tls (a local test CA and a few leaf certificates,
# including deliberately bad ones). They protect nothing: never reuse them anywhere else.
# Needs OpenSSL 3.4+ (for -not_before/-not_after). Run from the repository root.
set -euo pipefail
out="test-fixtures/tls"
mkdir -p "$out"
cd "$out"
rm -f ./*.pem ./*.key ./*.csr ./*.srl ./*.ext
days=36500

ca() { # name cn
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1.key" 2>/dev/null
  openssl req -x509 -new -key "$1.key" -subj "/CN=$2" -days $days -sha256 \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out "$1.pem"
}
leaf() { # name ca cn sans eku [not_before not_after]
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1.key" 2>/dev/null
  openssl req -new -key "$1.key" -subj "/CN=$3" -out "$1.csr"
  printf 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=%s\nsubjectAltName=%s\n' "$5" "$4" > "$1.ext"
  if [ $# -ge 7 ]; then
    openssl x509 -req -in "$1.csr" -CA "$2.pem" -CAkey "$2.key" -CAcreateserial -extfile "$1.ext" -sha256 \
      -not_before "$6" -not_after "$7" -out "$1.pem" 2>/dev/null
  else
    openssl x509 -req -in "$1.csr" -CA "$2.pem" -CAkey "$2.key" -CAcreateserial -extfile "$1.ext" -sha256 \
      -days $days -out "$1.pem" 2>/dev/null
  fi
  rm -f "$1.csr" "$1.ext"
}

ca ca "Steelwake Test CA"
ca other-ca "Untrusted Test CA"
leaf server ca localhost "DNS:localhost,IP:127.0.0.1,IP:::1" serverAuth
leaf wrong-host ca other.example.test "DNS:other.example.test" serverAuth
leaf untrusted-server other-ca localhost "DNS:localhost,IP:127.0.0.1" serverAuth
leaf expired-server ca localhost "DNS:localhost,IP:127.0.0.1" serverAuth 20200101000000Z 20200102000000Z
leaf client ca "steelwake-test-client" "DNS:client.test" clientAuth
leaf other-client other-ca "steelwake-intruder" "DNS:client.test" clientAuth
rm -f ./*.srl
ls
