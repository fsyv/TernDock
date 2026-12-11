#!/bin/bash
set -euo pipefail

if [ ! -f /.dockerenv ] || [ "$(id -u)" != 0 ]; then
    printf '%s\n' 'Run this fixture as root in a disposable Docker container.' >&2
    exit 1
fi
if [ -S /tmp/.X11-unix/X97 ]; then
    printf '%s\n' 'Display :97 is already in use.' >&2
    exit 1
fi

fixture=$(mktemp -d /tmp/netcatty-tigervnc.XXXXXX)
export DISPLAY=:97
export HOME="$fixture"
printf '%s\n' vfixture | tigervncpasswd -f > "$fixture/password"
openssl req -x509 -days 1 -nodes -newkey rsa:2048 -subj /CN=netcatty-vnc-fixture \
    -keyout "$fixture/fixture.key" -out "$fixture/fixture.crt" 2>"$fixture/openssl.log"
Xtigervnc "$DISPLAY" -rfbport 5997 -localhost yes -SecurityTypes X509Vnc \
    -X509Cert "$fixture/fixture.crt" -X509Key "$fixture/fixture.key" \
    -PasswordFile "$fixture/password" -AlwaysShared -geometry 1024x768 -depth 24 \
    -ac -nolisten tcp >"$fixture/tigervnc.log" 2>&1 &
server=$!
children=("$server")
trap 'kill "${children[@]}" 2>/dev/null || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
for attempt in {1..50}; do
    [ ! -S /tmp/.X11-unix/X97 ] || break
    kill -0 "$server"
    sleep 0.1
done
openbox --startup 'xterm -geometry 100x34+10+10 -bg navy -fg white -T Netcatty-VNC-Fixture -e /bin/bash --noprofile --norc' \
    >"$fixture/openbox.log" 2>&1 &
children+=("$!")
tigervncconfig -nowin >"$fixture/vncconfig.log" 2>&1 &
children+=("$!")
printf '%s\n' "Fixture logs are in $fixture"
wait "$server"
