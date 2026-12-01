#!/usr/bin/env bash
# =============================================================================
# PodMesh MeshFS — 1-Click Proxmox VE Storage Plugin Installer
# =============================================================================
# This script installs and enables the official MeshFS plugin for Proxmox VE:
#  1. Copies MeshFSPlugin.pm into /usr/share/perl5/PVE/Storage/Custom/
#  2. Creates the target directory /mnt/pve/<storage_id>
#  3. Registers the storage stanza in /etc/pve/storage.cfg
#  4. Reloads Proxmox daemons (pvedaemon, pveproxy, pvestatd)
#  5. Verifies connectivity and storage health
# =============================================================================

set -euo pipefail

# Output colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
NC='\033[0m'

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PLUGIN_SOURCE="${SCRIPT_DIR}/MeshFSPlugin.pm"
TARGET_DIR="/usr/share/perl5/PVE/Storage/Custom"
TARGET_FILE="${TARGET_DIR}/MeshFSPlugin.pm"
LEGACY_TARGET="/usr/share/perl5/PVE/Storage/MeshFSPlugin.pm"

# Customizable configuration variables (via CLI options or environment)
STORAGE_ID="${STORAGE_ID:-meshfs}"
SERVER="${SERVER:-127.0.0.1}"
PORT="${PORT:-7443}"
VOLUME="${VOLUME:-default}"
STORAGE_PATH="${STORAGE_PATH:-/mnt/pve/${STORAGE_ID}}"
SHARED="${SHARED:-1}"
CONTENT="${CONTENT:-images,rootdir,backup,iso,vztmpl,snippets}"
DRY_RUN="${DRY_RUN:-0}"

usage() {
    cat << EOF
Usage: $0 [OPTIONS]

Options:
  -s, --storage-id ID     Proxmox storage identifier (default: meshfs)
  -h, --server IP/HOST    MeshFS node address (default: 127.0.0.1)
  -p, --port PORT         MeshFS REST API port (default: 7443)
  -v, --volume VOL        MeshFS volume name (default: default)
  -m, --path PATH         Local mount path (default: /mnt/pve/<storage-id>)
      --shared 0|1        Enable cluster-shared storage flag (default: 1)
      --content LIST      Allowed content types (default: images,rootdir,backup,iso,vztmpl,snippets)
      --dry-run           Print planned actions without executing them
      --help              Display this help message

Example:
  sudo $0 --storage-id meshfs-cluster --server 192.0.2.50 --port 7443 --shared 1
EOF
    exit 0
}

# Parse CLI arguments
while [[ $# -gt 0 ]]; do
    case "$1" in
        -s|--storage-id) STORAGE_ID="$2"; shift 2 ;;
        -h|--server) SERVER="$2"; shift 2 ;;
        -p|--port) PORT="$2"; shift 2 ;;
        -v|--volume) VOLUME="$2"; shift 2 ;;
        -m|--path) STORAGE_PATH="$2"; shift 2 ;;
        --shared) SHARED="$2"; shift 2 ;;
        --content) CONTENT="$2"; shift 2 ;;
        --dry-run) DRY_RUN=1; shift ;;
        --help) usage ;;
        *) echo -e "${RED}[ERROR] Unknown option: $1${NC}" >&2; usage ;;
    esac
done

echo -e "${BLUE}====================================================================${NC}"
echo -e "${CYAN}      PodMesh MeshFS — Proxmox VE Storage Plugin Deployment         ${NC}"
echo -e "${BLUE}====================================================================${NC}"
echo -e "  • Storage ID   : ${GREEN}${STORAGE_ID}${NC}"
echo -e "  • API Server   : ${GREEN}http://${SERVER}:${PORT}${NC}"
echo -e "  • Target Volume: ${GREEN}${VOLUME}${NC}"
echo -e "  • Local Path   : ${GREEN}${STORAGE_PATH}${NC}"
echo -e "  • Shared Mode  : ${GREEN}${SHARED}${NC}"
echo -e "  • Content      : ${GREEN}${CONTENT}${NC}"
echo -e "${BLUE}--------------------------------------------------------------------${NC}"

# 1. Check root privileges
if [[ $EUID -ne 0 ]] && [[ "$DRY_RUN" -eq 0 ]]; then
    echo -e "${RED}[ERROR] This script must be run with root privileges (sudo).${NC}" >&2
    exit 1
fi

# 2. Verify MeshFSPlugin.pm source file exists
if [[ ! -f "$PLUGIN_SOURCE" ]]; then
    echo -e "${RED}[ERROR] MeshFSPlugin.pm source not found: ${PLUGIN_SOURCE}${NC}" >&2
    exit 1
fi

# 3. Check Perl dependencies on Debian/Proxmox
echo -e "${YELLOW}[1/5] Checking system Perl modules...${NC}"
MISSING_PKGS=()
if ! perl -MLWP::UserAgent -e 1 2>/dev/null; then
    MISSING_PKGS+=("libwww-perl")
fi
if ! perl -MJSON -e 1 2>/dev/null; then
    MISSING_PKGS+=("libjson-perl")
fi

if [[ ${#MISSING_PKGS[@]} -gt 0 ]]; then
    echo -e "${YELLOW}  -> Installing missing dependencies: ${MISSING_PKGS[*]}${NC}"
    if [[ "$DRY_RUN" -eq 0 ]]; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq && apt-get install -y -qq "${MISSING_PKGS[@]}"
    fi
fi
echo -e "${GREEN}  ✓ Perl dependencies verified.${NC}"

# 4. Copy plugin into Proxmox Custom directory
echo -e "${YELLOW}[2/5] Installing Perl plugin into Proxmox VE...${NC}"
if [[ "$DRY_RUN" -eq 0 ]]; then
    mkdir -p "${TARGET_DIR}"
    cp -f "${PLUGIN_SOURCE}" "${TARGET_FILE}"
    chmod 644 "${TARGET_FILE}"

    # Symlink in PVE/Storage for dual-namespace compatibility
    ln -sf "${TARGET_FILE}" "${LEGACY_TARGET}" 2>/dev/null || true

    # Validate Perl syntax compilation
    perl -I/usr/share/perl5 -c "${TARGET_FILE}"
fi
echo -e "${GREEN}  ✓ Plugin installed at ${TARGET_FILE}.${NC}"

# 5. Create mountpoint and local directory hierarchy
echo -e "${YELLOW}[3/5] Preparing local mountpoint...${NC}"
if [[ "$DRY_RUN" -eq 0 ]]; then
    mkdir -p "${STORAGE_PATH}"
    mkdir -p "${STORAGE_PATH}/images"
    mkdir -p "${STORAGE_PATH}/dump"
    mkdir -p "${STORAGE_PATH}/template/iso"
    mkdir -p "${STORAGE_PATH}/template/cache"
    mkdir -p "${STORAGE_PATH}/snippets"
    chmod 755 "${STORAGE_PATH}"
fi
echo -e "${GREEN}  ✓ Storage directories initialized under ${STORAGE_PATH}.${NC}"

# 6. Register storage stanza in /etc/pve/storage.cfg
echo -e "${YELLOW}[4/5] Configuring storage in /etc/pve/storage.cfg...${NC}"
STORAGE_CFG="/etc/pve/storage.cfg"

if [[ -f "$STORAGE_CFG" ]] && [[ -r "$STORAGE_CFG" ]]; then
    if grep -q -E "^meshfs:\s*${STORAGE_ID}\b" "$STORAGE_CFG" 2>/dev/null; then
        echo -e "${CYAN}  ℹ Storage '${STORAGE_ID}' is already declared in ${STORAGE_CFG}. Update parameters manually if needed.${NC}"
    else
        echo -e "${YELLOW}  -> Appending meshfs:${STORAGE_ID} stanza to ${STORAGE_CFG}...${NC}"
        if [[ "$DRY_RUN" -eq 0 ]]; then
            # Safety backup
            cp -a "$STORAGE_CFG" "${STORAGE_CFG}.bak.$(date +%s)"

            cat << CFG_EOF >> "$STORAGE_CFG"

meshfs: ${STORAGE_ID}
	path ${STORAGE_PATH}
	server ${SERVER}
	port ${PORT}
	volume ${VOLUME}
	content ${CONTENT}
	shared ${SHARED}
CFG_EOF
        fi
        echo -e "${GREEN}  ✓ Storage stanza added.${NC}"
    fi
else
    echo -e "${YELLOW}  ℹ ${STORAGE_CFG} is not accessible or not present (dry-run or standalone mode).${NC}"
fi

# 7. Reload Proxmox VE services
echo -e "${YELLOW}[5/5] Reloading Proxmox VE daemons...${NC}"
if [[ "$DRY_RUN" -eq 0 ]]; then
    for srv in pvedaemon pveproxy pvestatd; do
        if systemctl is-active --quiet "$srv" 2>/dev/null; then
            echo -e "  -> Reloading ${srv}..."
            systemctl reload-or-restart "$srv" || true
        fi
    done
fi
echo -e "${GREEN}  ✓ Proxmox services refreshed.${NC}"

# 8. Test connectivity to MeshFS
echo -e "${BLUE}--------------------------------------------------------------------${NC}"
echo -e "${CYAN}Checking MeshFS storage health...${NC}"
HTTP_STATUS=$(curl -s -m 3 "http://${SERVER}:${PORT}/api/v1/meshfs/status" || echo "FAIL")
if [[ "$HTTP_STATUS" != "FAIL" ]] && echo "$HTTP_STATUS" | grep -q '"ok":\s*true'; then
    echo -e "${GREEN}[SUCCESS] MeshFS daemon is healthy at http://${SERVER}:${PORT}.${NC}"
    if which pvesm >/dev/null 2>&1 && [[ -r /etc/pve/storage.cfg ]]; then
        echo -e "${CYAN}Proxmox status (pvesm status --storage ${STORAGE_ID}):${NC}"
        pvesm status --storage "${STORAGE_ID}" || true
    fi
else
    echo -e "${YELLOW}[WARNING] MeshFS daemon did not respond at http://${SERVER}:${PORT}.${NC}"
    echo -e "${YELLOW}Verify that the meshfs service is running: systemctl status meshfs${NC}"
fi

echo -e "${BLUE}====================================================================${NC}"
echo -e "${GREEN}Proxmox VE MeshFS Plugin installation completed!${NC}"
echo -e "${BLUE}====================================================================${NC}"
exit 0
