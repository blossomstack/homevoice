# Speaker firmware

The LX01 (Xiaomi Mi AI Speaker, Allwinner R16, 120 MB RAM) runs Tina Linux, Allwinner's OpenWrt. The homevoice firmware is the speaker's own root filesystem with Xiaomi's services taken out and the homevoice client put in. The kernel and drivers stay Xiaomi's: there is no source for them.

It starts from a rooted speaker: root SSH (dropbear). The keys live in the root filesystem (`/etc/dropbear/authorized_keys`), and the two slots can hold different keys, so `build.sh` takes the keys to install as an argument instead of keeping whatever the stock image had.

## What changes

- **Removed:** the Xiaoai assistant and wake word (`mibrain_service`, `mico_aivs_lab`, `pns`, ...), Mi Home and cloud links (`miio`, `messagingagent`, `xiaomi_dns_server`), China Mobile/Telecom plugins, Bluetooth, ADB, UPnP/DLNA, the media players, touch panel handlers, and the OTA cron job. See the list in `build.sh`.
- **Kept:** boot, Wi-Fi + DHCP (Wi-Fi settings live on `/data/wifi`), dnsmasq, ALSA, the LED server, cron, syslog, dropbear, and `aw_upgrade_autorun`, which marks a boot good (see below).
- **Added:** `/usr/bin/homevoice-speaker` and `/etc/init.d/homevoice`, restarted by procd if it dies.

Memory in use drops from about 98 MB to about 42 MB.

## Slots and why flashing is safe

There are two slots: kernel1 + rootfs1 (`nandb`, `nandc`) and kernel2 + rootfs2 (`nandd`, `nande`). The `misc` partition holds the boot record (`boot_rootfs`, `ota_reboot`, `last_success`, `sys1_failed`, `sys2_failed`).

`flash.sh` does what Xiaomi's updater does: it writes the slot that is not running, copies the running kernel beside it, verifies both by reading them back, refuses to go on unless the written slot holds the SSH key the script logs in with and starts dropbear (a slot without them locks you out for good: the speaker has to be opened), sets `ota_reboot=1` and reboots. The bootloader switches slots. At the very end of a successful boot, `aw_upgrade_autorun` records the slot as good (`last_success`, `boot_status=1`, clears `ota_reboot`). A slot that never gets that far is counted as failed, and the bootloader goes back to the last good one. The other slot keeps the previous system, so the next flash replaces that one.

`read_misc` doesn't work on this unit. To see the boot record, read the partition directly: `cat /dev/by-name/misc | head -c 352 | xxd`. Fields are 32-byte strings: `boot_rootfs` is at 0xe0 (0 = slot 1), `last_success` at 0x120.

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
- Playback: ALSA `default` (softvol → Xiaomi's EQ → dmix at 48 kHz). Loudness is card 0's `lineout volume` (0-31); at 0 the speaker is silent. The softvol control `mysoftvol` boots at 160/255, about -37 dB, which made even full line-out too quiet; the client sets it to 255 (0 dB) at start.
- Buttons (`/dev/input/event1`): 114 volume down, 115 volume up, 139 the play/mic button.
