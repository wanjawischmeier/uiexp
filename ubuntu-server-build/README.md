`nocloud` dir contains autoinstall instructions

```
workdir/
└── nocloud/
    ├── user-data
    └── meta-data（empty file）
└── snaps/
    ├── *.assert
    └── *.snap
```

Based on: https://zenn.dev/penbit_lab/articles/e183387de5f76c?locale=en

## First setup
```bash
# Install deps
sudo apt update && sudo apt install -y whois
sudo apt install -y xorriso squashfs-tools wget rsync
# Generate pw hash
mkpasswd -m sha-512
# (paste that into user-data)

# mount base iso
mkdir -p /tmp/iso-mount
mkdir -p ~/ubuntu-custom-iso
sudo mount -o loop ubuntu-24.04.4-live-server-amd64.iso /tmp/iso-mount
# (read only warning is normal on mount)
rsync -a /tmp/iso-mount/ ~/ubuntu-custom-iso/
sudo umount /tmp/iso-mount
sudo chown -R $USER:$USER ~/ubuntu-custom-iso
chmod -R u+w ~/ubuntu-custom-iso
```

## Make changes & repack
```bash
cp -r workdir/nocloud ~/ubuntu-custom-iso/
nano ~/ubuntu-custom-iso/boot/grub/grub.cfg
cd ~/ubuntu-custom-iso
xorriso -as mkisofs \
  -r -V "Ubuntu-Auto-Install" \
  -J -b boot/grub/i386-pc/eltorito.img \
  -c boot.catalog \
  -boot-load-size 4 -boot-info-table -no-emul-boot \
  -o ../custom-ubuntu-server.iso .
```

### Grub entry
```bash
menuentry "Try or Install Ubuntu Server" {
	set gfxpayload=keep
	linux	/casper/vmlinuz autoinstall "ds=nocloud;s=/cdrom/nocloud/" ---
	initrd	/casper/initrd
}
```


## Dependency list:
1. core24
2. mesa-2404
3. ubuntu-frame


## Download dep snaps
```bash
mkdir -p bundle
snap download core24 --channel=24/stable --target-directory=bundle
snap download mesa-2404 --channel=24/stable --target-directory=bundle
snap download ubuntu-frame --channel=24/stable --target-directory=bundle
```

## Install snaps
```bash
snap ack /path/core24_<revision>.assert
snap install /path/core24_<revision>.snap

snap ack /path/mesa-2404_<revision>.assert
snap install /path/mesa-2404_<revision>.snap

snap ack /path/ubuntu-frame_<revision>.assert
snap install /path/ubuntu-frame_<revision>.snap

snap install --dangerous /path/uiexp_<revision>.snap
```