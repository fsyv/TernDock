#!/bin/bash
set -euo pipefail

if [ ! -f /.dockerenv ] || [ "$(id -u)" != 0 ]; then
    printf '%s\n' 'Run this fixture as root in a disposable Docker container.' >&2
    exit 1
fi

username=nc-sftp-fixture
if id "$username" >/dev/null 2>&1; then
    printf '%s\n' 'Use a fresh container for the SSH fixture user.' >&2
    exit 1
fi
command -v sudo >/dev/null
command -v socat >/dev/null
test -x /usr/lib/openssh/sftp-server
ssh-keygen -A
useradd -m -s /bin/bash "$username"
printf '%s\n' "$username:NetcattyFixtureOnly0846" | chpasswd
{
    printf '%s\n' "Defaults:$username timestamp_timeout=0"
    printf '%s %s\n' "$username" 'ALL=(root) /usr/bin/sh -c printf SFTPREADY; exec /usr/lib/openssh/sftp-server -e'
} > /etc/sudoers.d/netcatty-sftp-fixture
chmod 0440 /etc/sudoers.d/netcatty-sftp-fixture
visudo -c -f /etc/sudoers.d/netcatty-sftp-fixture

install -d -m 0755 /run/sshd
base=/home/$username/Netcatty-sftp-acceptance
install -d -o "$username" -g "$username" "$base" "$base/copy source" "$base/copy source/empty folder"
printf '\1\0\377fixture' > "$base/copy source/数据.txt"
chown "$username:$username" "$base/copy source/数据.txt"
install -d -m 0700 "$base/root-only"
printf 'privileged fixture only\n' > "$base/root-only/内容.txt"
chmod 0600 "$base/root-only/内容.txt"

fixture=$(mktemp -d /tmp/netcatty-sftp.XXXXXX)
cat > "$fixture/sshd_config" <<EOF
Port 6022
ListenAddress 127.0.0.1
X11Forwarding yes
X11UseLocalhost yes
PidFile $fixture/sshd.pid
UsePAM yes
PasswordAuthentication yes
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers $username
Subsystem sftp /usr/lib/openssh/sftp-server
EOF
exec /usr/sbin/sshd -D -e -f "$fixture/sshd_config"
