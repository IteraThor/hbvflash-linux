# hbvflash-linux

A Linux app to flash the firmware of HBV USB cameras.
The program is called `hbvflash` (**HBV Flasher** in your app menu).

HBV cameras (the cameras sold for Autodarts DIY boards, among others) use a Realtek RTS5842 or RTS5829 USB bridge.
hbvflash talks to the chip directly over USB: pick your cameras, pick a `.rfw` firmware file, press **Flash**.

- Desktop app and command line in one small program
- Flashes several cameras in one go
- Saves each camera's current firmware before touching it
- Safe against interruptions: the camera only boots the new firmware after all of it has been written and
  verified. If anything goes wrong (unplugged, crash, power cut), the camera stays in update mode and you just
  flash it again.

## Supported cameras

| Camera | USB ID | Status |
| --- | --- | --- |
| HBV OV2710, 1V3 board (Realtek RTS5842, chip revision 0x6010) | `0bdc:2710` | tested |
| HBVCAM-F2655HD "Autodarts DIY Cam", 1V4 1024P board (Realtek RTS5829, chip revision 0xF000) | `0bdc:0010` (V0003), `0bdc:0011` (V0004) | tested: V0003 → V0004 on three cameras |
| Other HBV cameras with one of these chips | various | shown with "not tested yet"; the chip checks below still apply |

Before erasing anything hbvflash checks, in update mode, that the chip is a known one (RTS5842 revision 0x6010 /
0x9010, or RTS5829 revision 0xF000) with a known flash chip, and that the firmware file is an image for exactly that
chip. Anything else is refused. `hbvflash selftest <port>` checks that the flash can be unlocked and written,
using only the unused end of the flash.

Firmware files are in [`firmware/`](firmware/), one folder per camera model. You can also use a `.rfw` file
from your camera vendor, or a backup hbvflash made.

## Install

You need Rust (via [rustup](https://rustup.rs), or your distro's package if it is recent) and the GTK 4 /
libadwaita development files:

```sh
# Debian 12+, Ubuntu 23.04+, Raspberry Pi OS (Bookworm)
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev
# Fedora
sudo dnf install gcc pkgconf gtk4-devel libadwaita-devel cargo
# Arch
sudo pacman -S base-devel gtk4 libadwaita rust
```

Then:

```sh
git clone https://github.com/IteraThor/hbvflash-linux.git
cd hbvflash-linux
./install.sh
```

This builds the program, installs it to `~/.local/bin/hbvflash`, adds **HBV Flasher** to your app menu and installs
a USB permission rule (asks for your password once). `./uninstall.sh` removes it again.

### Why the USB rule?

To be flashed, the camera switches into the chip's built-in update mode, where it shows up as `0bda:5842`
or `0bda:5829` "USB Boot" instead of a webcam. Linux gives normal users no access to such a device. The rule
(`/etc/udev/rules.d/70-hbvflash.rules`) gives the logged-in user access to exactly these two USB IDs, nothing else.
If you installed an older version, run `./install.sh` again so the rule gets the second ID.
The app offers to install it for you if it is missing.

## Usage

### Desktop app

Start **HBV Flasher** (or run `hbvflash` without arguments).

1. Close Autodarts and any other app that uses the cameras.
2. Tick the cameras you want to flash.
3. **Choose…** the firmware file. The app shows the firmware's build date and USB ID.
4. Press **Flash**. Each camera takes about a minute. Don't unplug them meanwhile.

The folder button (top right) opens the backups folder.

### Command line

```sh
hbvflash list                                   # cameras and their USB ports
hbvflash check firmware.rfw                     # inspect a firmware file
hbvflash flash 1-2 firmware.rfw                 # flash the camera on port 1-2
hbvflash flash all firmware.rfw                 # flash every camera
hbvflash backup 1-2                             # save a camera's current firmware
hbvflash reboot 1-2                             # camera stuck in update mode -> start its firmware
```

Run `hbvflash --help` for everything. Ports are the USB ports as `hbvflash list` shows them (`1-2`, `3-1.4`, …),
because identical cameras often share the same serial number.

## Backups and going back

Before erasing, hbvflash reads the camera's whole flash and saves it to
`~/.local/share/hbvflash/backups/port<port>_<date>_<build>.bin`. To go back, flash that file like any firmware.

## If something goes wrong

- **The camera shows up as "Camera in update mode"**: its flash has no complete firmware (a flash was
  interrupted). Select it and flash again; it does not need to be a working camera for that.
- **"no permission for /dev/bus/usb/…"**: the USB rule is missing. Install it from the app or with
  `hbvflash install-rule`.
- **A camera was put into update mode but you don't want to flash it**: press **Restart** next to it, or unplug
  and replug it. Entering update mode alone changes nothing on the camera.

## How it works

See [docs/PROTOCOL.md](docs/PROTOCOL.md): the extension-unit mailbox, how the camera enters the ROM loader, the
flash write protection and the boot rule – worked out from the vendor tool, the camera firmware and the ROM.

## Disclaimer

Not affiliated with HBV, Realtek or Autodarts. Flashing firmware is at your own risk. hbvflash was built to be
careful (see above), but the wrong firmware file can still leave a camera that doesn't work until you flash a
correct one.
