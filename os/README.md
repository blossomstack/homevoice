# Speaker firmware

The LX01 (Xiaomi Mi AI Speaker, Allwinner R16, 120 MB RAM) runs Tina Linux, Allwinner's OpenWrt. The homevoice firmware is the speaker's own root filesystem with Xiaomi's services taken out and the homevoice client put in. The kernel and drivers stay Xiaomi's: there is no source for them.

It starts from a rooted speaker: root SSH (dropbear). The keys live in the root filesystem (`/etc/dropbear/authorized_keys`), and the two slots can hold different keys, so `build.sh` takes the keys to install as an argument instead of keeping whatever the stock image had.

## What changes

- **Removed:** the Xiaoai assistant and wake word (`mibrain_service`, `mico_aivs_lab`, `pns`, ...), Mi Home and cloud links (`miio`, `messagingagent`, `xiaomi_dns_server`), China Mobile/Telecom plugins, Bluetooth, ADB, UPnP/DLNA, the media players, touch panel handlers, and the OTA cron job. See the list in `build.sh`.
- **Kept:** boot, Wi-Fi + DHCP (Wi-Fi settings live on `/data/wifi`), dnsmasq, ALSA, the LED server, cron, syslog, dropbear, and `aw_upgrade_autorun`, which marks a boot good (see below).
- **Added:** `/usr/bin/homevoice-speaker` and `/etc/init.d/homevoice`, restarted by procd if it dies.

Memory in use drops from about 98 MB to about 42 MB.

## Slots and why flashing is safe

There are two slots: kernel1 + rootfs1 (`nandb`, `nandc`) and kernel2 + rootfs2 (`nandd`, `nande`). The `misc` partition holds the boot record as 32-byte text fields, in `write_misc` option order: `boot_status` (`-b`, 0x80), `sys1_failed` (`-a`), `sys2_failed` (`-d`), `boot_rootfs` (`-r`, 0xe0), `ota_reboot` (`-o`, 0x100), `last_success` (`-l`, 0x120). Slots are `0` (slot 1) and `1` (slot 2). `read_misc` doesn't work on this unit: read the partition directly (`/sbin/homevoice-bootcheck.sh` has a helper).

**What the bootloader does (tested 2026-12-13):** it boots the slot it booted last, and switches to the slot opposite `boot_rootfs` only when `ota_reboot=1`, `boot_status=1` and `boot_rootfs = last_success`. It never counts failures and never falls back by itself: an image that boots but can't be reached would stay forever. Xiaomi's end-of-boot marker (`aw_upgrade_autorun`) marked every boot good, so it is replaced.

**Fallback:** `homevoice-bootcheck` runs right after the partitions appear. On a slot other than the last good one (kept in `/data/homevoice/good-slot`), it first arms a switch back (`ota_reboot=1`, `boot_status=1`, `boot_rootfs = last_success =` this slot), so any reboot lands on the old slot: its own give-up after 3 minutes, a kernel panic (the kernel reboots after 3 s), or someone replugging a hung speaker (there is no hardware watchdog). Once dropbear runs with keys and the client holds a connection to the server, it disarms and records the slot as good. `/data/homevoice/boot.log` records every boot. `DRILL=1 os/build.sh …` builds an image that never counts as healthy; flashing it must end back on the old slot within about 2 minutes (it did, 2026-12-13).

`flash.sh` writes the slot that is not running, copies the running kernel beside it, verifies both by reading them back, refuses to go on unless the written slot holds the SSH key the script logs in with and starts dropbear (a slot without them locks you out: the speaker has to be opened), then asks the bootloader to switch and reboots. The other slot keeps the previous system, so the next flash replaces that one.

## Build and flash

```bash
# 1. Read the running slot's rootfs off the speaker (once; keep a full backup of every partition too)
ssh lx01 'cat /dev/by-name/rootfs2' > stock-rootfs.img      # or rootfs1, whichever /proc/cmdline says

# 2. Build (Linux + root, so file owners survive)
cargo zigbuild --release -p homevoice-speaker --target armv7-unknown-linux-musleabihf
docker run --rm -v "$PWD:/w" -w /w debian:trixie-slim sh -c \
  'apt-get update -qq && apt-get install -y -qq squashfs-tools >/dev/null &&
   os/build.sh stock-rootfs.img target/armv7-unknown-linux-musleabihf/release/homevoice-speaker authorized_keys homevoice-rootfs.img'

# 3. Configure, then flash
ssh lx01 'mkdir -p /data/homevoice && printf "SERVER=ws://<server>:8795/speaker\nNAME=lx01\nVOLUME=20\n" > /data/homevoice/config'
ssh lx01 'cat > /data/homevoice/token' < token.txt
os/flash.sh homevoice-rootfs.img lx01
```

Build from the stock image, not from an earlier homevoice image: `build.sh` refuses an image that lacks the services it removes.

## Audio facts the client relies on

- Mics: card 1 (`hw:1,0`, AC108), 8 TDM slots of S24_LE in 32-bit containers, left-justified. Four slots are the mics, the next one is the speaker's output (loopback), three are unused. Which slot comes first changes every time the device is opened; the client finds the mics as the loudest four consecutive slots.
- Playback: ALSA `default` (softvol → Xiaomi's EQ → dmix at 48 kHz). Loudness is card 0's `headphone volume` (0-63, 1 dB a step; the amplifier hangs off the headphone output); `lineout volume` changes nothing audible (measured 2026-12-13). The softvol control `mysoftvol` boots at 160/255, about -37 dB, which made even full line-out too quiet; the client sets it to 255 (0 dB) at start.
- Buttons (`/dev/input/event1`): 114 volume down, 115 volume up, 139 the play/mic button.
