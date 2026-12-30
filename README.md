# Provisioning nodo GPU

`provision-gpu-worker.sh` prepara una máquina Rocky/RHEL 9 desde cero para ofrecer su GPU a ClearML:

1. Repos EPEL + NVIDIA CUDA (`cuda-rhel9`) + Docker CE.
2. Driver NVIDIA vía DKMS (`kmod-nvidia-latest-dkms`, `nvidia-driver-cuda`), solo si falta `nvidia-smi`.
3. `nvidia-container-toolkit-base`, `nvidia-cdi-refresh` y CDI (`/var/run/cdi/nvidia.yaml`).
4. SELinux: `container_use_devices on` (persistente) si está en Enforcing.
5. Docker CE como servicio del sistema; usuario añadido al grupo `docker`.
6. venv Python 3.13 con `clearml-agent` y `~/clearml.conf` (modo 600, desde `.env`).
7. Servicio systemd de usuario `clearml-agent.service` con `CLEARML_DOCKER_SKIP_GPUS_FLAG=1`,
   `--docker`, `--gpus <id>`, `--create-queue`, cola configurable y
   `agent.extra_docker_arguments: ["--device=nvidia.com/gpu=all"]`.
8. Smoke test `docker run --device nvidia.com/gpu=... ubuntu:24.04 nvidia-smi -L`.

## Uso

```bash
cp .env.example .env
$EDITOR .env
bash provision-gpu-worker.sh
```

Tras crear el grupo `docker`, el script avisa de re-login; el servicio de usuario arranca entonces
(`systemctl --user enable --now clearml-agent.service`).

## Notas

- `--device=nvidia.com/gpu=...` sustituye a `--gpus all` de Docker porque el daemon no tiene un
  runtime nvidia configurado; el toolkit inyecta CDI y `CLEARML_DOCKER_SKIP_GPUS_FLAG=1` evita que el agente
  añada `--gpus` (falla con CDI).
- `--gpus`/`GPU_IDS` selecciona qué GPU registra el agente; `CDI_GPU` qué dispositivo CDI exponen los contenedores
  (`all` por defecto).
- Secure Boot activo: los módulos DKMS requieren enrollar la clave MOK (el script avisa).
- No ejecutar como root: los pasos de sistema usan `sudo` y los del agente viven en el home del usuario.
