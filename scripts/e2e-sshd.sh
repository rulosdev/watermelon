#!/bin/sh
# Starts a throwaway OpenSSH server on 127.0.0.1:${WM_E2E_PORT:-2222} for the end-to-end
# tests. It runs as the current user, with its own host key, client keys and
# authorized_keys under target/e2e-sshd/ — your ~/.ssh is never read or modified.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
dir="$here/target/e2e-sshd"
port="${WM_E2E_PORT:-2222}"
mkdir -p "$dir"
chmod 700 "$dir"
[ -f "$dir/host_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -f "$dir/host_ed25519" -C e2e-host
[ -f "$dir/client_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -f "$dir/client_ed25519" -C e2e-client
[ -f "$dir/client_enc" ] || ssh-keygen -q -t ed25519 -N 'test-passphrase' -f "$dir/client_enc" -C e2e-encrypted
cat "$dir/client_ed25519.pub" "$dir/client_enc.pub" > "$dir/authorized_keys"
chmod 600 "$dir/authorized_keys"
cat > "$dir/sshd_config" <<CFG
Port $port
ListenAddress 127.0.0.1
HostKey $dir/host_ed25519
PidFile $dir/sshd.pid
AuthorizedKeysFile $dir/authorized_keys
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
PermitTTY yes
AllowTcpForwarding yes
GatewayPorts no
AllowAgentForwarding no
X11Forwarding no
MaxAuthTries 10
Subsystem sftp internal-sftp
LogLevel VERBOSE
CFG
echo "e2e sshd: 127.0.0.1:$port, files in $dir"
exec "$(command -v sshd || echo /usr/bin/sshd)" -D -e -f "$dir/sshd_config"
