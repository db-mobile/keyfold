# The SSH bastion of the live tests (scripts/servers.sh): sshd that
# forwards TCP, one user, key pairs made on first start and a password.
# Test use only; the credentials are in the repository on purpose.
#
# Three servers run in it (entrypoint.sh): the bastion itself, one that
# only offers keyboard-interactive (PAM asks for the password), and a
# second hop for jump-host tests.
FROM alpine:3.22
RUN apk add --no-cache openssh-server openssh-server-pam openssh-keygen linux-pam \
 && ssh-keygen -A \
 && adduser -D -s /bin/sh tunnel \
 && echo 'tunnel:keyfold-test' | chpasswd \
 && mkdir -p /keys /home/tunnel/.ssh \
 && printf 'auth required pam_unix.so\naccount required pam_unix.so\nsession required pam_unix.so\n' > /etc/pam.d/sshd
COPY entrypoint.sh /entrypoint.sh
ENTRYPOINT ["/bin/sh", "/entrypoint.sh"]
