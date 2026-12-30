#!/usr/bin/env bash
# Provisiona un nodo de contribución GPU desde cero (Rocky/RHEL 9):
# driver NVIDIA (DKMS) + CDI + Docker CE + agente ClearML en venv de usuario.
# Ejecutar como usuario normal (usa sudo para pasos de sistema). Idempotente.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -f "$SCRIPT_DIR/.env" ]]; then
  set -a
  # shellcheck disable=SC1091
  . "$SCRIPT_DIR/.env"
  set +a
fi

log() { printf '\n== %s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

[[ ${EUID} -ne 0 ]] || die "ejecuta como usuario normal, no root (el script usa sudo)"
command -v sudo >/dev/null || die "falta sudo"

: "${CLEARML_API_SERVER:?define CLEARML_API_SERVER (ver .env.example)}"
: "${CLEARML_WEB_SERVER:?define CLEARML_WEB_SERVER}"
: "${CLEARML_FILES_SERVER:?define CLEARML_FILES_SERVER}"
: "${CLEARML_ACCESS_KEY:?define CLEARML_ACCESS_KEY}"
: "${CLEARML_SECRET_KEY:?define CLEARML_SECRET_KEY}"

CLEARML_QUEUE="${CLEARML_QUEUE:-gpu-$(hostname -s | tr '[:upper:]' '[:lower:]')}"
GPU_IDS="${GPU_IDS:-0}"
CDI_GPU="${CDI_GPU:-all}"
CLEARML_AGENT_VERSION="${CLEARML_AGENT_VERSION:-}"
CLEARML_DEFAULT_IMAGE="${CLEARML_DEFAULT_IMAGE:-nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04}"
VENV_DIR="${VENV_DIR:-$HOME/venvs/clearml-agent}"
FORCE_CONF="${FORCE_CONF:-0}"
CONF_FILE="$HOME/clearml.conf"
UNIT_DIR="$HOME/.config/systemd/user"
UNIT_FILE="$UNIT_DIR/clearml-agent.service"

log "Preflight"
. /etc/os-release
case "${ID:-}" in
  rocky|rhel|almalinux) ;;
  *) die "SO no soportado: ${PRETTY_NAME:-desconocido} (requerido Rocky/RHEL 9)" ;;
esac
[[ "${VERSION_ID%%.*}" == "9" ]] || die "requerido EL9, detectado ${VERSION_ID:-?}"
command -v lspci >/dev/null || sudo dnf install -y pciutils
lspci | grep -qi nvidia || die "no se detecta GPU NVIDIA en lspci"

log "Repositorios (EPEL, CUDA, Docker)"
rpm -q epel-release >/dev/null 2>&1 || sudo dnf install -y epel-release
if [[ ! -f /etc/yum.repos.d/cuda-rhel9.repo ]]; then
  sudo curl -fsSL -o /etc/yum.repos.d/cuda-rhel9.repo \
    https://developer.download.nvidia.com/compute/cuda/repos/rhel9/x86_64/cuda-rhel9.repo
fi
if [[ ! -f /etc/yum.repos.d/docker-ce.repo ]]; then
  sudo curl -fsSL -o /etc/yum.repos.d/docker-ce.repo \
    https://download.docker.com/linux/rhel/docker-ce.repo
fi

log "Driver NVIDIA (DKMS) y toolkit CDI"
if command -v nvidia-smi >/dev/null 2>&1; then
  echo "nvidia-smi ya presente: $(nvidia-smi --query-gpu=driver_version --format=csv,noheader | head -1)"
else
  if command -v mokutil >/dev/null 2>&1 && mokutil --sb-state 2>/dev/null | grep -qi enabled; then
    echo "AVISO: Secure Boot activo; los módulos DKMS deben firmarse/inscribirse o no cargarán."
  fi
  KERNEL="$(uname -r)"
  if ! rpm -q "kernel-devel-$KERNEL" >/dev/null 2>&1; then
    sudo dnf install -y "kernel-devel-$KERNEL" || die "kernel-devel-$KERNEL no disponible: actualiza el sistema y reinicia antes de reintentar"
  fi
  sudo dnf install -y gcc make dkms kmod-nvidia-latest-dkms nvidia-driver-cuda
  sudo modprobe nvidia 2>/dev/null || true
  nvidia-smi -L || die "driver instalado pero no operativo; reinicia y vuelve a ejecutar el script"
fi
rpm -q nvidia-container-toolkit-base >/dev/null 2>&1 || sudo dnf install -y nvidia-container-toolkit-base

if [[ -f /usr/lib/systemd/system/nvidia-cdi-refresh.service ]]; then
  sudo systemctl enable --now nvidia-cdi-refresh.path
  sudo systemctl start nvidia-cdi-refresh.service
fi
if [[ ! -f /var/run/cdi/nvidia.yaml && ! -f /etc/cdi/nvidia.yaml ]]; then
  sudo nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml
fi
nvidia-ctk cdi list >/dev/null || die "CDI sin dispositivos GPU"
echo "CDI: $(nvidia-ctk cdi list | grep -c 'nvidia.com/gpu' || true) dispositivos"

log "SELinux: permitir dispositivos a contenedores"
if command -v getenforce >/dev/null 2>&1 && [[ "$(getenforce)" == "Enforcing" ]]; then
  if ! getsebool container_use_devices | grep -q ' --> on'; then
    sudo setsebool -P container_use_devices on
  fi
fi

log "Docker CE"
sudo dnf install -y docker-ce docker-ce-cli containerd.io
sudo systemctl enable --now docker
if ! id -nG "$USER" | grep -qw docker; then
  sudo usermod -aG docker "$USER"
  echo "usuario $USER añadido al grupo docker (hará falta re-login)"
fi

log "Agente ClearML en venv ($VENV_DIR)"
python3.13 --version >/dev/null 2>&1 || sudo dnf install -y python3.13
if [[ ! -x "$VENV_DIR/bin/python" ]]; then
  python3.13 -m venv "$VENV_DIR"
fi
"$VENV_DIR/bin/python" -m pip install --upgrade pip
if [[ -n "$CLEARML_AGENT_VERSION" ]]; then
  "$VENV_DIR/bin/python" -m pip install --upgrade "clearml-agent==$CLEARML_AGENT_VERSION"
else
  "$VENV_DIR/bin/python" -m pip install --upgrade clearml-agent
fi

log "Configurar $CONF_FILE"
if [[ -f "$CONF_FILE" && "$FORCE_CONF" != "1" ]]; then
  echo "ya existe; no se modifica (FORCE_CONF=1 para regenerar)"
else
  umask 077
  cat >"$CONF_FILE" <<EOF
# Generado por provisioning_script/provision-gpu-worker.sh
api {
    api_server: "${CLEARML_API_SERVER}"
    web_server: "${CLEARML_WEB_SERVER}"
    files_server: "${CLEARML_FILES_SERVER}"
    credentials {"access_key": "${CLEARML_ACCESS_KEY}", "secret_key": "${CLEARML_SECRET_KEY}"}
}
agent {
    extra_docker_arguments: ["--device=nvidia.com/gpu=${CDI_GPU}"]
    default_docker {
        image: "${CLEARML_DEFAULT_IMAGE}"
    }
}
EOF
  chmod 600 "$CONF_FILE"
fi

log "Servicio systemd de usuario"
mkdir -p "$UNIT_DIR"
cat >"$UNIT_FILE" <<EOF
[Unit]
Description=ClearML Agent GPU worker (queue ${CLEARML_QUEUE})
After=network-online.target

[Service]
WorkingDirectory=${HOME}
Type=simple
Environment=CLEARML_DOCKER_SKIP_GPUS_FLAG=1
ExecStart=${VENV_DIR}/bin/clearml-agent daemon --foreground --create-queue --gpus ${GPU_IDS} --queue ${CLEARML_QUEUE} --docker
Restart=always
RestartSec=10

[Install]
WantedBy=default.target
EOF
sudo loginctl enable-linger "$USER"
systemctl --user daemon-reload
systemctl --user enable clearml-agent.service

log "Verificación GPU en contenedor"
DOCKER_VERIFY="docker run --rm --device nvidia.com/gpu=${CDI_GPU} docker.io/library/ubuntu:24.04 nvidia-smi -L"
if id -nG "$USER" | grep -qw docker; then
  eval "$DOCKER_VERIFY" || die "docker no ve la GPU con --device nvidia.com/gpu=${CDI_GPU}"
  systemctl --user restart clearml-agent.service
  systemctl --user --no-pager --lines=10 status clearml-agent.service || true
else
  echo "Re-login requerido para grupo docker. Verificación/arranque tras re-login:"
  echo "  $DOCKER_VERIFY"
  echo "  systemctl --user enable --now clearml-agent.service"
fi
echo "OK: provisionamiento completado (cola ${CLEARML_QUEUE})"
