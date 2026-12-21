#!/bin/sh
# Makes the tests' throwaway CA and the `localhost` certificate it signs, which Dovecot and the
# hostile server present. The certificate lasts 825 days, the most macOS accepts, so run this again
# before it expires: the tests then fail with `Tls("invalid peer certificate: Expired")`. It needs
# OpenSSL 3: macOS's LibreSSL writes EC keys with explicit curve parameters, which rustls refuses.
set -eu
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

openssl req -x509 -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 \
    -subj "/CN=laravel-mailbox-sync test CA" -keyout "$work/ca.key" -out test-only-ca.pem \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"

openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=localhost" \
    -keyout test-only-localhost.key -out "$work/localhost.csr"
printf '%s\n' "basicConstraints=critical,CA:FALSE" "keyUsage=critical,digitalSignature" \
    "extendedKeyUsage=serverAuth" "subjectAltName=DNS:localhost" > "$work/localhost.ext"
openssl x509 -req -in "$work/localhost.csr" -CA test-only-ca.pem -CAkey "$work/ca.key" \
    -CAcreateserial -CAserial "$work/ca.srl" -days 825 -extfile "$work/localhost.ext" \
    -out test-only-localhost.pem
# Dovecot reads the key as its own user.
chmod 644 test-only-localhost.key
