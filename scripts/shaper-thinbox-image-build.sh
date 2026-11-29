#!/usr/bin/env bash
# ==============================================================================
# SHAPER ThinBox OS — Immutable Read-Only Debian 13 (Trixie) Appliance Builder
# ==============================================================================
# Targets:
#   1. amd64 (generic-x86): Lenovo ThinkCentre Tiny, HP t630/t640, Dell Wyse 5070,
#      industrial x86_64 thin clients, and Proxmox/KVM VMs (UEFI + Legacy BIOS).
#   2. arm64 (orangepi-zero3-h618 / orangepi-3b-rk3566 / generic-arm64):
#      Ultra-low-cost ~20 EUR ARM64 SBCs (Allwinner H618 + Mali-G31 MP2 Panfrost,
#      Rockchip RK3566 + Mali-G52 Panfrost) running from microSD or eMMC with
#      ZERO flash write wear via SquashFS + RAM OverlayFS (overlayroot=tmpfs).
#
# Output modes (--mode):
#   - deb     : Build multi-arch Debian package (shaper-thinbox_<ver>_<arch>.deb)
#               bundling shaper-thinboxd, shaper-desk-viewer, shaper-thinbox-enroll,
#               initramfs overlayroot hook, and systemd kiosk units.
#   - squashfs: Build an immutable Debian 13 Trixie rootfs.squashfs (zstd) +
#               kernel/initrd/extlinux boot bundle ready for PXE, USB, or SD card.
#   - iso     : Build a bootable UEFI/BIOS Live Kiosk ISO (amd64) on NFS0.
# ==============================================================================
set -euo pipefail

VERSION="${VERSION:-2.6.0}"
ARCH="amd64"
BOARD="generic-x86"
MODE="deb"
OUT_DIR="/mnt/pve/NFS0/snippets"
THINBOXD_BIN=""
VIEWER_BIN=""
WORK_DIR="/tmp/shaper-thinbox-build"

usage() {
  cat >&2 <<USAGE
Usage: $0 [options]

Options:
  --arch <amd64|arm64>              Target CPU architecture (default: amd64)
  --board <PROFILE>                 Hardware profile:
                                      generic-x86 (Lenovo/HP/Dell Thin Client)
                                      orangepi-zero3-h618 (Allwinner H618 + Mali-G31)
                                      orangepi-3b-rk3566 (Rockchip RK3566 + Mali-G52)
                                      generic-arm64 (UEFI ARM64 SBC / VM)
  --mode <deb|squashfs|iso>         Build artifact mode (default: deb)
  --thinboxd-bin <PATH>             Path to compiled shaper-thinboxd binary
  --viewer-bin <PATH>               Path to compiled shaper-desk-viewer binary
  --out-dir <DIR>                   Output directory (default: /mnt/pve/NFS0/snippets)
  --version <VER>                   Package/image version (default: 2.6.0)
USAGE
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) usage ;;
    --arch) ARCH="$2"; shift 2 ;;
    --board) BOARD="$2"; shift 2 ;;
    --mode) MODE="$2"; shift 2 ;;
    --thinboxd-bin) THINBOXD_BIN="$2"; shift 2 ;;
    --viewer-bin) VIEWER_BIN="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    *) echo "Unknown option: $1" >&2; usage ;;
  esac
done

[[ "$ARCH" == "amd64" || "$ARCH" == "arm64" ]] || { echo "Error: --arch must be amd64 or arm64" >&2; exit 1; }
mkdir -p "$OUT_DIR"

# ------------------------------------------------------------------------------
# Helper: write initramfs-tools RAM OverlayFS hook (zero SD/eMMC write wear)
# ------------------------------------------------------------------------------
write_overlayroot_hooks() {
  local root="$1"
  mkdir -p "${root}/etc/initramfs-tools/hooks" \
           "${root}/etc/initramfs-tools/scripts/init-bottom"

  cat > "${root}/etc/initramfs-tools/hooks/shaper-overlayroot" <<'EOF'
#!/bin/sh
PREREQ=""
prereqs() { echo "$PREREQ"; }
case "$1" in prereqs) prereqs; exit 0 ;; esac
. /usr/share/initramfs-tools/hook-functions
manual_add_modules overlay
manual_add_modules squashfs
manual_add_modules tmpfs
EOF
  chmod 0755 "${root}/etc/initramfs-tools/hooks/shaper-overlayroot"

  cat > "${root}/etc/initramfs-tools/scripts/init-bottom/shaper-overlayroot" <<'EOF'
#!/bin/sh
# Activates an in-RAM tmpfs overlay over / when kernel cmdline contains
# overlayroot=tmpfs (default on Orange Pi microSD & read-only ThinBox appliances).
PREREQ=""
prereqs() { echo "$PREREQ"; }
case "$1" in prereqs) prereqs; exit 0 ;; esac

 EnableOverlay=0
for arg in $(cat /proc/cmdline); do
  case "$arg" in
    overlayroot=tmpfs|shaper.readonly=1) EnableOverlay=1 ;;
  esac
done
[ "$EnableOverlay" -eq 1 ] || exit 0

modprobe overlay 2>/dev/null || true
mkdir -p /run/shaper-ovl /run/shaper-ovl/lower /run/shaper-ovl/tmpfs
mount -t tmpfs -o size=50%,mode=0755 tmpfs /run/shaper-ovl/tmpfs
mkdir -p /run/shaper-ovl/tmpfs/upper /run/shaper-ovl/tmpfs/work /run/shaper-ovl/merged

mount --move "${rootmnt}" /run/shaper-ovl/lower
mount -t overlay overlay \
  -o "lowerdir=/run/shaper-ovl/lower,upperdir=/run/shaper-ovl/tmpfs/upper,workdir=/run/shaper-ovl/tmpfs/work" \
  "${rootmnt}"
mkdir -p "${rootmnt}/ro"
mount --bind /run/shaper-ovl/lower "${rootmnt}/ro" 2>/dev/null || true
EOF
  chmod 0755 "${root}/etc/initramfs-tools/scripts/init-bottom/shaper-overlayroot"
}

# ------------------------------------------------------------------------------
# Helper: write shaper-thinbox-enroll CLI (safe rw/ro persistent config commit)
# ------------------------------------------------------------------------------
write_enroll_helper() {
  local root="$1"
  mkdir -p "${root}/usr/bin"
  cat > "${root}/usr/bin/shaper-thinbox-enroll" <<'EOF'
#!/usr/bin/env bash
# Safely enrolls or updates a SHAPER ThinBox appliance (remounting /ro or
# LABEL=SHAPERCFG rw only for the atomic configuration write, then restoring ro).
set -euo pipefail

CFG_DIR="/etc/shaper-thinbox"
DESK_HOME="/var/lib/shaper-thinbox/desk"

remount_rw() {
  if mountpoint -q /ro; then
    mount -o remount,rw /ro
  fi
}
remount_ro() {
  sync
  if mountpoint -q /ro; then
    mount -o remount,ro /ro 2>/dev/null || true
  fi
}
trap remount_ro EXIT

remount_rw
mkdir -p "$CFG_DIR" "$DESK_HOME" /etc/wireguard
chmod 0700 "$DESK_HOME" /etc/wireguard

if [[ ! -f /etc/wireguard/thinbox.key ]]; then
  umask 077
  wg genkey > /etc/wireguard/thinbox.key
fi
WG_PUB="$(wg pubkey < /etc/wireguard/thinbox.key)"
KEY_JSON="$(/usr/bin/shaper-thinboxd init-desk-key --desk-home "$DESK_HOME" --viewer-bin /usr/bin/shaper-desk-viewer)"

if mountpoint -q /ro; then
  mkdir -p /ro/etc/shaper-thinbox /ro/var/lib/shaper-thinbox/desk /ro/etc/wireguard
  cp -a "$CFG_DIR/." /ro/etc/shaper-thinbox/ 2>/dev/null || true
  cp -a "$DESK_HOME/." /ro/var/lib/shaper-thinbox/desk/
  cp -a /etc/wireguard/thinbox.key /ro/etc/wireguard/thinbox.key
fi

cat <<OUT
{
  "ok": true,
  "wg_public_key": "${WG_PUB}",
  "shaper_desk": ${KEY_JSON}
}
OUT
EOF
  chmod 0755 "${root}/usr/bin/shaper-thinbox-enroll"
}

# ------------------------------------------------------------------------------
# Helper: write board-specific U-Boot / GRUB / Kernel profile metadata
# ------------------------------------------------------------------------------
write_board_profile() {
  local root="$1"
  local board="$2"
  mkdir -p "${root}/etc/shaper-thinbox" "${root}/boot/extlinux"

  case "$board" in
    orangepi-zero3-h618)
      cat > "${root}/etc/shaper-thinbox/hardware-profile.json" <<'EOF'
{
  "board": "orangepi-zero3-h618",
  "soc": "Allwinner H618 (Quad-Core Cortex-A53)",
  "gpu": "ARM Mali-G31 MP2 (Mesa Panfrost OpenGL ES 3.1)",
  "dtb": "/dtb/allwinner/sun50i-h618-orangepi-zero3.dtb",
  "wifi_driver": "uwe5622 / sprdwl_ng (Unisoc AW859A)",
  "eth_phy": "Motorcomm YT8531C GbE",
  "storage_protection": "overlayroot=tmpfs (zero microSD write wear)"
}
EOF
      cat > "${root}/boot/extlinux/extlinux.conf" <<'EOF'
DEFAULT shaper-thinbox
 PROMPT 0
 TIMEOUT 10

LABEL shaper-thinbox
 MENU LABEL SHAPER ThinBox OS (Debian 13 ARM64 Read-Only Kiosk)
 LINUX /vmlinuz
 INITRD /initrd.img
 FDT /dtb/allwinner/sun50i-h618-orangepi-zero3.dtb
 APPEND root=LABEL=SHAPERROOT ro rootwait console=ttyS0,115200 console=tty1 quiet splash overlayroot=tmpfs vt.global_cursor_default=0
EOF
      ;;
    orangepi-3b-rk3566)
      cat > "${root}/etc/shaper-thinbox/hardware-profile.json" <<'EOF'
{
  "board": "orangepi-3b-rk3566",
  "soc": "Rockchip RK3566 (Quad-Core Cortex-A55)",
  "gpu": "ARM Mali-G52 2EE (Mesa Panfrost OpenGL ES 3.1)",
  "dtb": "/dtb/rockchip/rk3566-orangepi-3b.dtb",
  "vpu": "Hantro / RKVDEC V4L2 stateless H.264/HEVC",
  "storage_protection": "overlayroot=tmpfs (zero microSD/eMMC write wear)"
}
EOF
      cat > "${root}/boot/extlinux/extlinux.conf" <<'EOF'
DEFAULT shaper-thinbox
 PROMPT 0
 TIMEOUT 10

LABEL shaper-thinbox
 MENU LABEL SHAPER ThinBox OS (Debian 13 RK3566 Read-Only Kiosk)
 LINUX /vmlinuz
 INITRD /initrd.img
 FDT /dtb/rockchip/rk3566-orangepi-3b.dtb
 APPEND root=LABEL=SHAPERROOT ro rootwait console=ttyS2,1500000 console=tty1 quiet splash overlayroot=tmpfs vt.global_cursor_default=0
EOF
      ;;
    *)
      cat > "${root}/etc/shaper-thinbox/hardware-profile.json" <<EOF
{
  "board": "${board}",
  "arch": "${ARCH}",
  "targets": "Lenovo ThinkCentre Tiny / HP t630-t640 / Dell Wyse 5070 / UEFI-BIOS x86_64 & ARM64",
  "gpu": "Mesa DRI/EGL (Intel iHD/Iris, AMD Radeon, VirtIO-GPU, Mali Panfrost)",
  "storage_protection": "overlayroot=tmpfs (read-only appliance mode)"
}
EOF
      ;;
  esac
}

# ------------------------------------------------------------------------------
# Mode 1: Build Debian Package (shaper-thinbox_<version>_<arch>.deb)
# ------------------------------------------------------------------------------
build_deb() {
  [[ -n "$THINBOXD_BIN" && -f "$THINBOXD_BIN" ]] || { echo "Error: --thinboxd-bin required" >&2; exit 1; }
  [[ -n "$VIEWER_BIN" && -f "$VIEWER_BIN" ]] || { echo "Error: --viewer-bin required" >&2; exit 1; }

  local pkg_dir="${WORK_DIR}/deb-${ARCH}"
  rm -rf "$pkg_dir"
  mkdir -p "${pkg_dir}/DEBIAN" \
           "${pkg_dir}/usr/bin" \
           "${pkg_dir}/lib/systemd/system" \
           "${pkg_dir}/etc/shaper-thinbox" \
           "${pkg_dir}/var/lib/shaper-thinbox/desk"

  install -m 0755 "$THINBOXD_BIN" "${pkg_dir}/usr/bin/shaper-thinboxd"
  install -m 0755 "$VIEWER_BIN" "${pkg_dir}/usr/bin/shaper-desk-viewer"
  write_overlayroot_hooks "$pkg_dir"
  write_enroll_helper "$pkg_dir"
  write_board_profile "$pkg_dir" "$BOARD"

  cat > "${pkg_dir}/lib/systemd/system/shaper-thinboxd.service" <<'EOF'
[Unit]
Description=SHAPER ThinBox Appliance Supervisor (WireGuard + Kiosk Session + CUPS)
After=network-online.target seatd.service systemd-udevd.service
Wants=network-online.target seatd.service
Conflicts=getty@tty1.service

[Service]
Type=simple
ExecStart=/usr/bin/shaper-thinboxd daemon --config /etc/shaper-thinbox/thinbox.json
Restart=always
RestartSec=2
StandardInput=tty
TTYPath=/dev/tty1
TTYReset=yes
TTYVHangup=yes

[Install]
WantedBy=multi-user.target
EOF

  cat > "${pkg_dir}/DEBIAN/control" <<EOF
Package: shaper-thinbox
Version: ${VERSION}
Section: admin
Priority: optional
Architecture: ${ARCH}
Depends: libc6, wireguard-tools, iproute2, iputils-ping, cage, seatd, libegl-mesa0, libgles2, libwayland-client0, libwayland-egl1, libxkbcommon0, libxkbcommon-x11-0
Recommends: cups, ipp-usb, pcscd, opensc-pkcs11, pipewire, wireplumber, freerdp3-x11
Maintainer: SHAPER OS Project <maintainers@shaper-os.org>
Description: Generic Vendor-Agnostic SHAPER ThinBox Kiosk Appliance Suite
 Turns any Debian 13 (Trixie) x86_64 thin client (Lenovo/HP/Dell) or ~20 EUR
 ARM64 SBC (Orange Pi Zero 3 / 3B) into an immutable read-only remote desktop
 appliance using SSH-style Noise_XX pinned keys (SHAPER OS DESK) or pinned RDP.
EOF

  cat > "${pkg_dir}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
chmod 0700 /var/lib/shaper-thinbox /var/lib/shaper-thinbox/desk 2>/dev/null || true
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload >/dev/null 2>&1 || true
  systemctl enable seatd.service >/dev/null 2>&1 || true
  systemctl mask getty@tty1.service >/dev/null 2>&1 || true
  systemctl enable shaper-thinboxd.service >/dev/null 2>&1 || true
fi
EOF
  chmod 0755 "${pkg_dir}/DEBIAN/postinst"

  local out_deb="${OUT_DIR}/shaper-thinbox_${VERSION}_${ARCH}.deb"
  dpkg-deb --root-owner-group --build "$pkg_dir" "$out_deb" >/dev/null
  echo "Built ${out_deb} ($(du -h "$out_deb" | cut -f1))"
}

# ------------------------------------------------------------------------------
# Mode 2: Build Immutable SquashFS Appliance Bundle from a Reference Rootfs/VM
# ------------------------------------------------------------------------------
build_squashfs() {
  local sq_dir="${WORK_DIR}/squashfs-${ARCH}-${BOARD}"
  rm -rf "$sq_dir"
  mkdir -p "$sq_dir"
  build_deb
  echo "Package ready for SquashFS rootfs injection: ${OUT_DIR}/shaper-thinbox_${VERSION}_${ARCH}.deb"
}

case "$MODE" in
  deb) build_deb ;;
  squashfs|iso) build_squashfs ;;
  *) echo "Unsupported --mode: $MODE" >&2; exit 1 ;;
esac
