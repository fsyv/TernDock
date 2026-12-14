#!/bin/bash
set -euo pipefail

if [ ! -f /.dockerenv ] || [ "$(id -u)" != 0 ]; then
    printf '%s\n' 'Run this fixture as root in a disposable Docker container.' >&2
    exit 1
fi
if ps -C xrdp,xrdp-sesman -o stat= | grep -q '^[^Z]'; then
    printf '%s\n' 'An xrdp instance is already running in the container.' >&2
    exit 1
fi

fixture=$(mktemp -d /tmp/netcatty-xrdp.XXXXXX)
username=netcatty-rdp-fixture
if ! id "$username" >/dev/null 2>&1; then
    useradd -m -s /bin/bash "$username"
fi
printf '%s\n' "$username:netcattyfixture426" | chpasswd
fixture_home=$(getent passwd "$username" | cut -d: -f6)
cat > "$fixture_home/startwm.sh" <<'EOF'
#!/bin/sh
exec openbox --startup 'xterm -geometry 100x34+10+10 -bg navy -fg white -T Netcatty-RDP-Fixture -e /bin/bash --noprofile --norc'
EOF
chown "$username:$username" "$fixture_home/startwm.sh"
chmod u+x "$fixture_home/startwm.sh"

openssl req -x509 -days 1 -nodes -newkey rsa:2048 -subj /CN=netcatty-rdp-fixture \
    -keyout "$fixture/fixture.key" -out "$fixture/fixture.crt" 2>"$fixture/openssl.log"
sed -e 's,^port=3389$,port=tcp://127.0.0.1:3391,' \
    -e 's,^security_layer=.*,security_layer=tls,' \
    -e 's,^autorun=.*,autorun=Xorg,' \
    -e "s,^certificate=.*,certificate=$fixture/fixture.crt," \
    -e "s,^key_file=.*,key_file=$fixture/fixture.key," \
    /etc/xrdp/xrdp.ini > "$fixture/xrdp.ini"
sed -e 's,^KillDisconnected=.*$,KillDisconnected=true,' \
    -e 's,^DisconnectedTimeLimit=.*$,DisconnectedTimeLimit=10,' \
    -e 's,^Policy=.*$,Policy=UBD,' \
    /etc/xrdp/sesman.ini > "$fixture/sesman.ini"
/bin/sh /usr/share/xrdp/socksetup

xrdp-sesman -n -c "$fixture/sesman.ini" >"$fixture/sesman.log" 2>&1 &
sesman=$!
xrdp -n -c "$fixture/xrdp.ini" >"$fixture/xrdp.log" 2>&1 &
server=$!
cleanup() {
    kill "$server" "$sesman" 2>/dev/null || true
    pkill -u "$username" || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
printf '%s\n' "Fixture logs are in $fixture"
wait "$server"
