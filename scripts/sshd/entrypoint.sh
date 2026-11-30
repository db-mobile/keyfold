#!/bin/sh
# usage: entrypoint.sh <port>
# <port> is the bastion, <port>+1 asks keyboard-interactive only, <port>+2
# is the second hop of a jump chain.
set -eu
PORT="${1:-22}"
if [ ! -f /keys/id_ed25519 ]; then
  ssh-keygen -q -t ed25519 -N "" -C keyfold-test -f /keys/id_ed25519
  ssh-keygen -q -t ed25519 -N "keyfold-pass" -C keyfold-test-pass -f /keys/id_ed25519_pass
  ssh-keygen -q -t ed25519 -N "" -C keyfold-test-ca -f /keys/user_ca
  ssh-keygen -q -t ed25519 -N "" -C keyfold-test-cert -f /keys/id_ed25519_cert
  ssh-keygen -q -s /keys/user_ca -I keyfold-test -n tunnel -V +1d /keys/id_ed25519_cert.pub
fi
cat /keys/id_ed25519.pub /keys/id_ed25519_pass.pub > /home/tunnel/.ssh/authorized_keys
chown -R tunnel:tunnel /home/tunnel/.ssh
chmod 700 /home/tunnel/.ssh
chmod 600 /home/tunnel/.ssh/authorized_keys

common="-o PerSourcePenalties=no -o ListenAddress=127.0.0.1 -o AllowTcpForwarding=yes -o PermitRootLogin=no -o MaxSessions=64 -o MaxStartups=64 -o TrustedUserCAKeys=/keys/user_ca.pub"
/usr/sbin/sshd.pam -e -p "$((PORT + 1))" $common -o PidFile=/run/sshd-kbd.pid \
  -o UsePAM=yes -o KbdInteractiveAuthentication=yes -o PasswordAuthentication=no -o PubkeyAuthentication=no
/usr/sbin/sshd -e -p "$((PORT + 2))" $common -o PidFile=/run/sshd-hop.pid -o PasswordAuthentication=yes
exec /usr/sbin/sshd -D -e -p "$PORT" $common -o PasswordAuthentication=yes
