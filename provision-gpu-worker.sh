#!/usr/bin/env bash
# Provisiona un nodo piloto ClearML (modo legado, solo pruebas internas):
# driver NVIDIA (DKMS) + CDI + Docker CE + agente ClearML en venv de usuario.
# Ejecutar como usuario normal (usa sudo para pasos de sistema). Idempotente.
# No instalar este daemon independiente en una GPU gestionada por Maritornes.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

log() { printf '\n== %s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

# Parser estricto de .env: line a line, sin source ni eval.
# Acepta solo `^[A-Z_][A-Z0-9_]*=` (y comentarios/blancos). Rechaza metacharacters de shell.
parse_env_file() {
  local file="$1" line lineno=0 name value
  while IFS= read -r line || [[ -n "$line" ]]; do
    lineno=$((lineno + 1))
    line="${line%$'\r'}"
    [[ -z "${line//[[:space:]]/}" ]] && continue
    if [[ "$line" =~ ^[[:space:]]*# ]]; then
      continue
    fi
    if [[ ! "$line" =~ ^([A-Z_][A-Z0-9_]*)=(.*)$ ]]; then
      die ".env:${lineno}: invalid line (expected NAME=value with NAME matching ^[A-Z_][A-Z0-9_]*$)"
    fi
    name="${BASH_REMATCH[1]}"
    value="${BASH_REMATCH[2]}"
    if [[ "$value" == *'$'* || "$value" == *'`'* ]]; then
      die ".env:${lineno}: ${name} contains shell metacharacters (\$ or backtick); rejected"
    fi
    if [[ "$value" =~ ^\"(.*)\"$ || "$value" =~ ^\'(.*)\'$ ]]; then
      value="${BASH_REMATCH[1]}"
    fi
    export -- "$name=$value"
  done <"$file"
}

host_gpu_list() {
  # Salida normalizada: una línea "index,uuid" por GPU visible.
  nvidia-smi --query-gpu=index,uuid --format=csv,noheader | awk -F', *' '{gsub(/ /, "", $2); print $1","$2}'
}

validate_gpu_selection() {
  # Uso: validate_gpu_selection "GPU_IDS" "CDI_GPU" < host_gpu_lines
  # Contrasta GPU_IDS y CDI_GPU contra las GPUs reales del host.
  local gpu_ids="$1" cdi_gpu="$2" idx uuid token
  local -a host_lines tokens
  local -A idx_to_uuid=() uuid_to_idx=() granted=()
  while IFS=, read -r idx uuid; do
    [[ -z "${idx:-}" ]] && continue
    host_lines+=("$idx,$uuid")
    idx_to_uuid["$idx"]="$uuid"
    uuid_to_idx["$uuid"]="$idx"
  done
  [[ ${#host_lines[@]} -gt 0 ]] || die "no GPU detected by nvidia-smi"

  IFS=',' read -r -a tokens <<<"$gpu_ids"
  for token in "${tokens[@]}"; do
    token="${token// /}"
    [[ -z "$token" ]] && die "GPU_IDS has an empty element: '${gpu_ids}'"
    if [[ "$token" =~ ^[0-9]+$ ]]; then
      [[ -n "${idx_to_uuid[$token]:-}" ]] || die "GPU_IDS asks for index ${token}, not present (host GPUs: ${!idx_to_uuid[*]})"
      granted["${idx_to_uuid[$token]}"]=1
    elif [[ "$token" == GPU-* || "$token" == MIG-* ]]; then
      [[ -n "${uuid_to_idx[$token]:-}" ]] || die "GPU_IDS asks for uuid ${token}, not present"
      granted["$token"]=1
    else
      die "GPU_IDS element not an index or uuid: '${token}'"
    fi
  done
  [[ ${#granted[@]} -gt 0 ]] || die "GPU_IDS grants no GPU"
  [[ ${#granted[@]} -le ${#host_lines[@]} ]] || die "GPU_IDS grants ${#granted[@]} GPUs but host exposes ${#host_lines[@]}"

  if [[ "$cdi_gpu" == "all" ]]; then
    [[ ${#granted[@]} -eq ${#host_lines[@]} ]] || die "CDI_GPU=all exposes every host GPU but GPU_IDS grants only ${#granted[@]} of ${#host_lines[@]}; pin an index or uuid"
  elif [[ "$cdi_gpu" =~ ^[0-9]+$ ]]; then
    [[ -n "${idx_to_uuid[$cdi_gpu]:-}" ]] || die "CDI_GPU asks for index ${cdi_gpu}, not present"
    [[ -n "${granted[${idx_to_uuid[$cdi_gpu]}]:-}" ]] || die "CDI_GPU outside GPU_IDS grant"
  elif [[ "$cdi_gpu" == GPU-* || "$cdi_gpu" == MIG-* ]]; then
    [[ -n "${uuid_to_idx[$cdi_gpu]:-}" ]] || die "CDI_GPU asks for uuid ${cdi_gpu}, not present"
    [[ -n "${granted[$cdi_gpu]:-}" ]] || die "CDI_GPU outside GPU_IDS grant"
  else
    die "CDI_GPU must be an index, a GPU uuid or 'all': '${cdi_gpu}'"
  fi
}

main() {
  if [[ -f "$SCRIPT_DIR/.env" ]]; then
    parse_env_file "$SCRIPT_DIR/.env"
  fi

  [[ ${EUID} -ne 0 ]] || die "run as a normal user, not root (the script uses sudo)"
  command -v sudo >/dev/null || die "sudo is required"

  : "${CLEARML_API_SERVER:?define CLEARML_API_SERVER (see .env.example)}"
  : "${CLEARML_WEB_SERVER:?define CLEARML_WEB_SERVER}"
  : "${CLEARML_FILES_SERVER:?define CLEARML_FILES_SERVER}"
  : "${CLEARML_ACCESS_KEY:?define CLEARML_ACCESS_KEY}"
  : "${CLEARML_SECRET_KEY:?define CLEARML_SECRET_KEY}"
  # Version obligatoria: sin default, nunca "latest".
  : "${CLEARML_AGENT_VERSION:?define CLEARML_AGENT_VERSION pinned in .env.example}"

  CLEARML_QUEUE="${CLEARML_QUEUE:-gpu-$(hostname -s | tr '[:upper:]' '[:lower:]')}"
  GPU_IDS="${GPU_IDS:-0}"
  CDI_GPU="${CDI_GPU:-0}"
  # Imagen fijada por digest (resuelto vía registry oficial, 2026-12-31).
  CUDA_IMAGE_REF="nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04"
  CUDA_IMAGE_DIGEST="sha256:d725ef37f6fcdd569b652e7a6432f9b050ff71fa1f858946ea9b705704b1581a"
  CLEARML_DEFAULT_IMAGE="${CLEARML_DEFAULT_IMAGE:-${CUDA_IMAGE_REF}@${CUDA_IMAGE_DIGEST}}"
  [[ "$CLEARML_DEFAULT_IMAGE" == *"@sha256:"* ]] || die "CLEARML_DEFAULT_IMAGE must be pinned by digest (@sha256:...)"
  VENV_DIR="${VENV_DIR:-$HOME/venvs/clearml-agent}"
  FORCE_CONF="${FORCE_CONF:-0}"
  CONF_FILE="$HOME/clearml.conf"
  UNIT_DIR="$HOME/.config/systemd/user"
  UNIT_FILE="$UNIT_DIR/clearml-agent.service"

  log "Preflight"
  # shellcheck disable=SC1091
  . /etc/os-release
  case "${ID:-}" in
    rocky|rhel|almalinux) ;;
    *) die "unsupported OS: ${PRETTY_NAME:-unknown} (Rocky/RHEL 9 required)" ;;
  esac
  [[ "${VERSION_ID%%.*}" == "9" ]] || die "EL9 required, got ${VERSION_ID:-?}"
  command -v lspci >/dev/null || sudo dnf install -y pciutils
  lspci | grep -qi nvidia || die "no NVIDIA GPU detected in lspci"

  log "Repositories (EPEL, CUDA, Docker)"
  rpm -q epel-release >/dev/null 2>&1 || sudo dnf install -y epel-release
  if [[ ! -f /etc/yum.repos.d/cuda-rhel9.repo ]]; then
    sudo curl -fsSL -o /etc/yum.repos.d/cuda-rhel9.repo \
      https://developer.download.nvidia.com/compute/cuda/repos/rhel9/x86_64/cuda-rhel9.repo
  fi
  if [[ ! -f /etc/yum.repos.d/docker-ce.repo ]]; then
    sudo curl -fsSL -o /etc/yum.repos.d/docker-ce.repo \
      https://download.docker.com/linux/rhel/docker-ce.repo
  fi

  log "NVIDIA driver (DKMS) and CDI toolkit"
  if command -v nvidia-smi >/dev/null 2>&1; then
    echo "nvidia-smi already present: $(nvidia-smi --query-gpu=driver_version --format=csv,noheader | head -1)"
  else
    if command -v mokutil >/dev/null 2>&1 && mokutil --sb-state 2>/dev/null | grep -qi enabled; then
      echo "WARNING: Secure Boot enabled; DKMS modules must be signed/enrolled or they will not load."
    fi
    KERNEL="$(uname -r)"
    if ! rpm -q "kernel-devel-$KERNEL" >/dev/null 2>&1; then
      sudo dnf install -y "kernel-devel-$KERNEL" || die "kernel-devel-$KERNEL unavailable: update, reboot and re-run"
    fi
    sudo dnf install -y gcc make dkms kmod-nvidia-latest-dkms nvidia-driver-cuda
    sudo modprobe nvidia 2>/dev/null || true
    nvidia-smi -L || die "driver installed but not operational; reboot and re-run the script"
  fi
  rpm -q nvidia-container-toolkit-base >/dev/null 2>&1 || sudo dnf install -y nvidia-container-toolkit-base

  if [[ -f /usr/lib/systemd/system/nvidia-cdi-refresh.service ]]; then
    sudo systemctl enable --now nvidia-cdi-refresh.path
    sudo systemctl start nvidia-cdi-refresh.service
  fi
  if [[ ! -f /var/run/cdi/nvidia.yaml && ! -f /etc/cdi/nvidia.yaml ]]; then
    sudo nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml
  fi
  nvidia-ctk cdi list >/dev/null || die "CDI has no GPU devices"
  echo "CDI: $(nvidia-ctk cdi list | grep -c 'nvidia.com/gpu' || true) devices"

  log "GPU grant validation (GPU_IDS=${GPU_IDS} CDI_GPU=${CDI_GPU})"
  local gpu_lines
  gpu_lines="$(host_gpu_list)" || die "nvidia-smi --query-gpu=index,uuid failed"
  validate_gpu_selection "$GPU_IDS" "$CDI_GPU" <<<"$gpu_lines"
  echo "Host GPUs:"
  printf '  %s\n' "$gpu_lines"

  log "SELinux: allow devices to containers"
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
    echo "user $USER added to docker group (re-login required)"
  fi

  log "ClearML agent in venv ($VENV_DIR)"
  python3.13 --version >/dev/null 2>&1 || sudo dnf install -y python3.13
  if [[ ! -x "$VENV_DIR/bin/python" ]]; then
    python3.13 -m venv "$VENV_DIR"
  fi
  "$VENV_DIR/bin/python" -m pip install --upgrade pip
  if [[ "$("$VENV_DIR/bin/python" -m pip show clearml-agent 2>/dev/null | awk '/^Version:/ {print $2}')" != "$CLEARML_AGENT_VERSION" ]]; then
    "$VENV_DIR/bin/python" -m pip install --upgrade "clearml-agent==$CLEARML_AGENT_VERSION"
  else
    echo "clearml-agent==$CLEARML_AGENT_VERSION already installed"
  fi

  log "Configure $CONF_FILE"
  if [[ -f "$CONF_FILE" && "$FORCE_CONF" != "1" ]]; then
    echo "already exists; leaving untouched (FORCE_CONF=1 to regenerate)"
  else
    umask 077
    cat >"$CONF_FILE" <<EOF
# Generated by Maritornes/provision-gpu-worker.sh (legacy ClearML pilot mode)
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

  log "User systemd service"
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

  log "Container GPU smoke test (CDI device ${CDI_GPU}, image ${CLEARML_DEFAULT_IMAGE})"
  DOCKER_VERIFY=(docker run --rm --device "nvidia.com/gpu=${CDI_GPU}" "${CLEARML_DEFAULT_IMAGE}" nvidia-smi -L)
  if id -nG "$USER" | grep -qw docker; then
    "${DOCKER_VERIFY[@]}" || die "docker cannot see GPU with --device nvidia.com/gpu=${CDI_GPU}"
    systemctl --user restart clearml-agent.service
    systemctl --user --no-pager --lines=10 status clearml-agent.service || true
  else
    echo "Re-login required for the docker group. Verification/start after re-login:"
    printf '  %q ' "${DOCKER_VERIFY[@]}"
    echo
    echo "  systemctl --user enable --now clearml-agent.service"
  fi
  echo "OK: provisioning completed (queue ${CLEARML_QUEUE})"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
