#!/bin/sh
# Builds the homevoice firmware rootfs from the speaker's own stock rootfs.
#
#   os/build.sh <stock-rootfs.img> <homevoice-speaker> <authorized_keys> <out.img>
#
# Runs as root on Linux with squashfs-tools (root keeps file owners intact), e.g.:
#   docker run --rm -v "$PWD:/w" -w /w debian:trixie-slim sh -c \
#     'apt-get update -qq && apt-get install -y -qq squashfs-tools >/dev/null && os/build.sh stock.img homevoice-speaker authorized_keys out.img'
#
# The stock image is Xiaomi's firmware: read it off your own speaker (see os/README.md);
# it is not in this repo. The kernel and drivers stay Xiaomi's (there is no source for
# them); this removes Xiaomi's services and adds the homevoice client.
#
# `authorized_keys` replaces the image's root SSH keys. It is required: the keys live in
# the read-only rootfs, and the two slots of a speaker can hold different keys, so an
# image built from the "wrong" slot would lock out whoever flashes it.
set -eu

stock=$1 client=$2 keys=$3 out=$4
grep -q '^ssh-' "$keys" || { echo "$keys has no SSH keys" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root

unsquashfs -q -d "$root" "$stock"

# Xiaomi's assistant, cloud links, carrier plugins, Bluetooth, OTA and the media stack
# that served them. What stays: boot, Wi-Fi + DHCP + dnsmasq, ALSA, LEDs, cron, syslog,
# dropbear, and the end-of-boot marker (aw_upgrade_autorun) that tells the bootloader
# this slot works.
for svc in adbd alarm bluetooth cmcc_andlink cmcc_dm cmcc_ims mediaplayer messagingagent \
	mibrain_service mico_ai_crontab mico_aivs_lab mico_helper miio mitv-disc nano_httpd \
	pns pns_ubus_helper quickplayer telecom_plugin touchpad voip volctl xiaomi_dns_server; do
	[ -e "$root/etc/init.d/$svc" ] || { echo "no service $svc in this image" >&2; exit 1; }
	rm -f "$root/etc/init.d/$svc" "$root"/etc/rc.d/S*"$svc" "$root"/etc/rc.d/K*"$svc"
done
sed -i -e '/pns refresh/d' -e '/check_mediaplayer_status/d' -e '/ota slient/d' "$root/etc/crontabs/root"

install -m 755 "$client" "$root/usr/bin/homevoice-speaker"
install -m 755 "$here/files/etc/init.d/homevoice" "$root/etc/init.d/homevoice"
ln -sf ../init.d/homevoice "$root/etc/rc.d/S95homevoice"
ln -sf ../init.d/homevoice "$root/etc/rc.d/K10homevoice"
install -m 644 "$here/files/etc/banner" "$root/etc/banner"
install -m 600 "$keys" "$root/etc/dropbear/authorized_keys"

# The boot marker: Xiaomi's marks every boot good at the end; ours arms a switch back
# when a new slot starts and marks it good only once SSH and the server connection work,
# so a broken image falls back instead of sticking (files/sbin/homevoice-bootcheck.sh).
[ -e "$root/etc/rc.d/S99aw_upgrade_autorun" ] || { echo "no S99aw_upgrade_autorun in this image" >&2; exit 1; }
rm -f "$root/etc/rc.d/S99aw_upgrade_autorun"
install -m 755 "$here/files/sbin/homevoice-bootcheck.sh" "$root/sbin/homevoice-bootcheck.sh"
install -m 755 "$here/files/etc/init.d/homevoice-bootcheck" "$root/etc/init.d/homevoice-bootcheck"
ln -sf ../init.d/homevoice-bootcheck "$root/etc/rc.d/S12homevoice-bootcheck"
# DRILL=1 builds an image that never counts as healthy, to prove the fallback works.
if [ "${DRILL:-0}" = 1 ]; then
	touch "$root/etc/homevoice-drill"
	echo "DRILL image: it will never mark itself good" >&2
fi

rm -f "$out"
mksquashfs "$root" "$out" -comp xz -b 262144 -all-root -noappend -quiet
size=$(stat -c %s "$out")
limit=33554432 # the rootfs partitions are 32 MiB
[ "$size" -le "$limit" ] || { echo "image is $size bytes, over $limit" >&2; exit 1; }
echo "built $out: $size bytes"
