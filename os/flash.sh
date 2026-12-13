#!/bin/sh
# Flashes a homevoice rootfs to the speaker's spare slot and reboots into it.
#
#   os/flash.sh <rootfs.img> [ssh-host]      (default host: lx01)
#
# The LX01 has two slots (kernel1+rootfs1, kernel2+rootfs2). This writes the slot that
# is NOT running, copies the running kernel next to it (the rootfs's kernel modules
# must match), verifies both by reading them back, checks the written slot holds this
# machine's SSH key, then asks the bootloader to switch: it boots the slot opposite
# boot_rootfs only when ota_reboot=1 and boot_status=1 (tested 2026-12-13; it never
# falls back by itself). The new system arms its own switch back as it starts and
# disarms only once SSH and the server connection work (homevoice-bootcheck.sh), so
# a broken image returns to this slot after 3 minutes, or when the speaker is replugged.
set -eu

img=$1 host=${2:-lx01}
q() { ssh -o LogLevel=ERROR "$host" "echo @@; $1" 2>&1 | awk 'f; /^@@$/ {f=1}'; }
md5() { if command -v md5sum >/dev/null; then md5sum | cut -d' ' -f1; else command md5 -q; fi; }

root=$(q 'cat /proc/cmdline' | sed -n 's/.*root=\/dev\/\([a-z]*\).*/\1/p')
case $root in
	nandc) cur=1 new=2 ;;
	nande) cur=2 new=1 ;;
	*) echo "unexpected root device '$root'" >&2; exit 1 ;;
esac
echo "running slot $cur, writing slot $new"

size=$(wc -c < "$img" | tr -d ' ')
want=$(md5 < "$img")
ssh -o LogLevel=ERROR "$host" "dd of=/dev/by-name/rootfs$new bs=64k 2>/dev/null && sync" < "$img"
got=$(q "head -c $size /dev/by-name/rootfs$new | md5sum" | cut -d' ' -f1)
[ "$got" = "$want" ] || { echo "rootfs$new readback mismatch ($got != $want)" >&2; exit 1; }
echo "rootfs$new written and verified"

# Never boot a slot we can't get back into: the SSH keys live in the read-only rootfs,
# and losing them means someone has to open the speaker. Check the bytes just written,
# on the speaker, for the very key this script logs in with, and for dropbear itself.
# Fails closed: nothing below (kernel copy, slot switch, reboot) runs.
keyfile=$(ssh -G "$host" | awk '$1 == "identityfile" {print $2; exit}' | sed "s|^~|$HOME|")
blob=$(awk '{print $2}' "$keyfile.pub" 2>/dev/null)
[ -n "$blob" ] || { echo "can't read $keyfile.pub to check the image's SSH keys" >&2; exit 1; }
check=$(q "mkdir -p /tmp/hvcheck && mount -t squashfs -o ro /dev/by-name/rootfs$new /tmp/hvcheck && \
	{ grep -c '$blob' /tmp/hvcheck/etc/dropbear/authorized_keys; ls /tmp/hvcheck/etc/rc.d/ | grep -c dropbear; }; \
	umount /tmp/hvcheck" | tr '\n' ' ')
case $check in
	[1-9]*\ [1-9]*) echo "rootfs$new has this machine's SSH key and starts dropbear" ;;
	*) echo "REFUSING to switch slots: rootfs$new lacks $keyfile.pub or dropbear (check: '$check')" >&2; exit 1 ;;
esac

q "dd if=/dev/by-name/kernel$cur of=/dev/by-name/kernel$new bs=64k 2>/dev/null && sync"
k1=$(q "md5sum /dev/by-name/kernel$cur" | cut -d' ' -f1)
k2=$(q "md5sum /dev/by-name/kernel$new" | cut -d' ' -f1)
[ "$k1" = "$k2" ] || { echo "kernel$new copy mismatch" >&2; exit 1; }
echo "kernel$new copied from kernel$cur and verified"

# boot_rootfs = the running slot ("0" = slot 1), so "opposite" is the new one.
q "write_misc -b 1 -o 1 -r $((cur - 1)) -l $((cur - 1)) && sync"
echo "rebooting into slot $new"
q 'reboot' || true
sleep 20
for _ in $(seq 1 30); do
	if now=$(q 'cat /proc/cmdline' 2>/dev/null) && [ -n "$now" ]; then
		echo "back up: $(echo "$now" | sed -n 's/.*\(root=[^ ]*\).*/\1/p')"
		q 'ps | grep [h]omevoice-speaker' || true
		exit 0
	fi
	sleep 5
done
echo "no ssh after 3 minutes. Check the homevoice server log for the speaker connecting: if it did, the slot booted and SSH itself is the problem; if not, a slot that fails to boot is retried, then the bootloader falls back" >&2
exit 1
