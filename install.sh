#!/bin/sh
# Build hbvflash and install it for the current user: the program in ~/.local/bin, a menu entry, and the
# USB permission rule (asks for your password once, via sudo).
set -e
cd "$(dirname "$0")"

cargo build --release

install -Dm755 target/release/hbvflash "$HOME/.local/bin/hbvflash"
desktop="$HOME/.local/share/applications/io.github.hbvflash.HbvFlash.desktop"
install -Dm644 data/io.github.hbvflash.HbvFlash.desktop "$desktop"
sed -i "s|^Exec=.*|Exec=$HOME/.local/bin/hbvflash|" "$desktop"
echo "installed $HOME/.local/bin/hbvflash and the menu entry \"HBV Flasher\""

if ! cmp -s data/70-hbvflash.rules /etc/udev/rules.d/70-hbvflash.rules; then
    echo "installing the USB permission rule (needs sudo)"
    sudo install -m 644 data/70-hbvflash.rules /etc/udev/rules.d/70-hbvflash.rules
    sudo udevadm control --reload-rules
    sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=0bda --attr-match=idProduct=5842
    sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=0bda --attr-match=idProduct=5829
fi
echo "done – start \"HBV Flasher\" from your app menu, or run: hbvflash --help"
