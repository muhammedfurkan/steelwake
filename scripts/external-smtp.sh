#!/usr/bin/env bash
# Opt-in: sends ONE real e-mail through a real SMTP provider with the adapter (plugins/steelwake-email/tests/external_smtp.rs).
# Run it yourself in your own terminal; the credentials stay in this shell's environment and are never written anywhere.
#
#   export STEELWAKE_EXTERNAL_SMTP_HOST=smtp.example.com
#   export STEELWAKE_EXTERNAL_SMTP_PORT=587
#   export STEELWAKE_EXTERNAL_SMTP_USER=you@example.com
#   export STEELWAKE_EXTERNAL_SMTP_TO=recipient@example.org
#   scripts/external-smtp.sh        # asks for the password (typed without echo, never stored) unless STEELWAKE_EXTERNAL_SMTP_PASS is set
set -eu
cd "$(dirname "$0")/.."
if [ -z "${STEELWAKE_EXTERNAL_SMTP_PASS:-}" ] && [ -r /dev/tty ]; then
  # Read from the terminal itself, so pasting several lines at once cannot feed this prompt by accident.
  read -rs -p "SMTP password for ${STEELWAKE_EXTERNAL_SMTP_USER:-the user} (not shown): " STEELWAKE_EXTERNAL_SMTP_PASS < /dev/tty || true
  echo
  export STEELWAKE_EXTERNAL_SMTP_PASS
fi
for v in HOST PORT USER PASS TO; do
  eval "[ -n \"\${STEELWAKE_EXTERNAL_SMTP_$v:-}\" ]" || { echo "STEELWAKE_EXTERNAL_SMTP_$v is not set" >&2; exit 2; }
done
# Build first with the password out of the environment, so no dependency build script or proc macro ever sees it;
# only the finished test binary is started with it.
built=$(env -u STEELWAKE_EXTERNAL_SMTP_PASS cargo test -p steelwake-email --test external_smtp --locked --no-run --message-format=json)
exe=$(printf '%s\n' "$built" | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -n 1)
[ -n "$exe" ] && [ -x "$exe" ] || { echo "could not find the built test binary" >&2; exit 1; }
cd plugins/steelwake-email # where `cargo test` would run it
exec "$exe" --ignored --nocapture
