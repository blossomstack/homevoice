#!/bin/sh
# Falls back to the last good slot when a new system can't be reached.
#
# The LX01 bootloader (tested 2026-12-13) never retries or falls back by itself. It
# reads the misc partition at boot and switches to the slot opposite boot_rootfs only
# when ota_reboot=1, boot_status=1 AND boot_rootfs = last_success; otherwise it boots
# whatever slot it booted last.
#
# So a TRIAL boot (a slot other than the last good one) first arms a switch back:
# ota_reboot=1, boot_status=1, boot_rootfs = last_success = this slot. Any reboot from
# then on (this script giving up, a kernel panic, someone pulling the plug on a hung
# speaker) lands on the old slot. Arming overwrites last_success, so the slot that last
# passed this check is kept in /data/homevoice/good-slot. Once dropbear runs with keys
# and the client holds a connection to the homevoice server, it disarms and records
# this slot as the good one. After 3 minutes without that, it reboots. /data/homevoice/hold-trial stops that reboot (to debug).
#
# Every boot appends the slot flags to /data/homevoice/boot.log.

LOG=/data/homevoice/boot.log
WAIT=180
[ -f /etc/homevoice-drill ] && WAIT=60 # a fallback drill image: never healthy

# The misc partition: 32-byte text fields (read_misc fails on this unit). write_misc
# options, same order: -b boot_status -a sys1_failed -d sys2_failed -r boot_rootfs
# -o ota_reboot -l last_success. Slots are "0" (rootfs1, nandc) and "1" (rootfs2, nande).
field() { dd if=/dev/by-name/misc bs=32 skip="$1" count=1 2>/dev/null | tr -d '\000\377'; }
slot=$(sed -n 's/.*root=\/dev\/\(nand[a-z]\).*/\1/p' /proc/cmdline)
case $slot in nandc) me=0 ;; nande) me=1 ;; *) me=unknown ;; esac
GOOD=/data/homevoice/good-slot
last=$(cat "$GOOD" 2>/dev/null || field 9)

log() {
	mkdir -p /data/homevoice
	echo "$(date '+%F %T') slot=$slot boot_status=$(field 4) boot_rootfs=$(field 7) ota_reboot=$(field 8) last_success=$(field 9): $*" >>"$LOG"
	tail -n 300 "$LOG" >"$LOG.tmp" && mv "$LOG.tmp" "$LOG"
}

good() {
	write_misc -o 0 -a 0 -d 0 -r "$me" -l "$me" -b 1
	echo "$me" >"$GOOD"
	sync
}

if [ "$me" = unknown ]; then
	log "unknown root device, leaving the flags alone"
	exit 0
fi

if [ "$me" = "$last" ]; then
	good
	log "normal boot, marked good"
	exit 0
fi

write_misc -o 1 -b 1 -r "$me" -l "$me"
sync
log "trial boot: armed the switch back to slot $last, checking for ${WAIT}s"

healthy() {
	[ -f /etc/homevoice-drill ] && return 1
	pidof dropbear >/dev/null || return 1
	grep -q '^ssh-' /etc/dropbear/authorized_keys 2>/dev/null || return 1
	[ -f /data/homevoice/config ] || return 1
	server=$(sed -n 's/^SERVER=//p' /data/homevoice/config | sed 's|^wss*://||; s|/.*||')
	netstat -tn 2>/dev/null | grep -q " $server .*ESTABLISHED"
}

(
	waited=0
	while [ "$waited" -lt "$WAIT" ]; do
		if healthy; then
			good
			log "healthy after ${waited}s: disarmed, marked good"
			exit 0
		fi
		sleep 5
		waited=$((waited + 5))
	done
	if [ -e /data/homevoice/hold-trial ]; then
		log "not healthy; held by /data/homevoice/hold-trial (still armed: the next reboot falls back)"
		exit 0
	fi
	log "not healthy after ${WAIT}s: rebooting into slot $last"
	sync
	reboot
) >/dev/null 2>&1 &
