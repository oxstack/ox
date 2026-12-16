#!/bin/sh
# Set up a Debian 13 server as an OX iroh relay. For initial provisioning.
#
#   sudo RELAY_HOSTNAME=relay-hel1.oxstack.eu ACME_CONTACT=you@example.org \
#        ADMIN_USER=oscar sh setup.sh
#
# Run it as root on a fresh server that was created with your SSH key. It
# copies root's authorized keys to ADMIN_USER and then turns off root and
# password login, so confirm you can log in as ADMIN_USER before you close
# the root session.
set -eu

: "${RELAY_HOSTNAME:?the DNS name that points at this server}"
: "${ACME_CONTACT:?the certificate contact address}"
: "${ADMIN_USER:?the login that replaces root}"
here="$(cd "$(dirname "$0")" && pwd)"
# The relay runs the iroh version the apps were built with. Run from a
# checkout, that is read from app/Cargo.lock; a copied folder must say it.
if [ -z "${IROH_RELAY_VERSION:-}" ] && [ -f "$here/../app/Cargo.lock" ]; then
  IROH_RELAY_VERSION="$(awk '/^name = "iroh-relay"$/ { getline; gsub(/version = |"/, ""); print; exit }' "$here/../app/Cargo.lock")"
fi
: "${IROH_RELAY_VERSION:?the iroh-relay version in app/Cargo.lock}"
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get -y -qq dist-upgrade
apt-get -y -qq install unattended-upgrades ufw sudo curl ca-certificates \
  build-essential cmake pkg-config

# Admin login in place of root.
id "$ADMIN_USER" >/dev/null 2>&1 || adduser --disabled-password --gecos "" "$ADMIN_USER"
usermod -aG sudo "$ADMIN_USER"
printf '%s ALL=(ALL) NOPASSWD:ALL\n' "$ADMIN_USER" > "/etc/sudoers.d/90-$ADMIN_USER"
chmod 440 "/etc/sudoers.d/90-$ADMIN_USER"
visudo -cf "/etc/sudoers.d/90-$ADMIN_USER" >/dev/null
home="$(getent passwd "$ADMIN_USER" | cut -d: -f6)"
install -d -m 700 -o "$ADMIN_USER" -g "$ADMIN_USER" "$home/.ssh"
[ -s "$home/.ssh/authorized_keys" ] ||
  install -m 600 -o "$ADMIN_USER" -g "$ADMIN_USER" /root/.ssh/authorized_keys "$home/.ssh/authorized_keys"
cat > /etc/ssh/sshd_config.d/10-ox.conf <<CONF
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
CONF
sshd -t
systemctl reload ssh

# Debian updates install themselves; a needed reboot happens at 04:00.
cat > /etc/apt/apt.conf.d/52ox-unattended <<'CONF'
Unattended-Upgrade::Origins-Pattern {
  "origin=Debian,codename=${distro_codename},label=Debian";
  "origin=Debian,codename=${distro_codename}-security,label=Debian-Security";
  "origin=Debian,codename=${distro_codename}-updates";
};
Unattended-Upgrade::Automatic-Reboot "true";
Unattended-Upgrade::Automatic-Reboot-Time "04:00";
Unattended-Upgrade::Remove-Unused-Dependencies "true";
CONF
cat > /etc/apt/apt.conf.d/20auto-upgrades <<'CONF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
CONF

ufw default deny incoming
ufw default allow outgoing
ufw allow 22/tcp
ufw allow 80/tcp
ufw allow 443/tcp
ufw allow 7842/udp
ufw --force enable

# The relay is built here, as the admin user, at that version.
if [ "$(/usr/local/bin/iroh-relay --version 2>/dev/null)" != "iroh-relay $IROH_RELAY_VERSION" ]; then
  su - "$ADMIN_USER" -c '[ -x ~/.cargo/bin/cargo ] || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal'
  su - "$ADMIN_USER" -c "\$HOME/.cargo/bin/cargo install iroh-relay --version =$IROH_RELAY_VERSION --features server,tls-aws-lc-rs --locked --force"
  install -m 755 "$home/.cargo/bin/iroh-relay" /usr/local/bin/iroh-relay
fi

id iroh-relay >/dev/null 2>&1 ||
  adduser --system --group --no-create-home --home /var/lib/iroh-relay iroh-relay
install -d -m 755 /etc/iroh-relay
sed -e "s/@RELAY_HOSTNAME@/$RELAY_HOSTNAME/" -e "s/@ACME_CONTACT@/$ACME_CONTACT/" \
  "$here/config.toml" > /etc/iroh-relay/config.toml
chown root:iroh-relay /etc/iroh-relay/config.toml
chmod 640 /etc/iroh-relay/config.toml
install -m 644 "$here/iroh-relay.service" /etc/systemd/system/iroh-relay.service
systemctl daemon-reload
systemctl enable iroh-relay
systemctl restart iroh-relay
