#!/bin/sh
# Remove what install.sh put in place. Backups in ~/.local/share/hbvflash/backups are kept.
set -e
rm -f "$HOME/.local/bin/hbvflash" "$HOME/.local/share/applications/io.github.hbvflash.HbvFlash.desktop"
if [ -f /etc/udev/rules.d/70-hbvflash.rules ]; then
    sudo rm -f /etc/udev/rules.d/70-hbvflash.rules
    sudo udevadm control --reload-rules
fi
echo "hbvflash removed (backups kept in ~/.local/share/hbvflash/backups)"
