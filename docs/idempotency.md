# Idempotencia del provisioning (modo legado)

Pasos verificables; los pasos de host requieren la máquina autorizada (Rocky 9).

## 1. Re-ejecución con driver ya presente

```bash
bash provision-gpu-worker.sh   # primera vez (host autorizado)
bash provision-gpu-worker.sh   # segunda vez
```

Esperado en la segunda: `nvidia-smi already present: <driver>`; no se llama a
`dnf install` de driver; `clearml-agent==<versión> already installed`;
`~/clearml.conf` intacto (`already exists; leaving untouched`); servicio
systemd reescrito con el mismo contenido; smoke test con el mismo `CDI_GPU`.

## 2. Re-ejecución con `nvidia-smi` ausente

En una VM/contendor de prueba sin driver (o desinstalando temporalmente):

```bash
sudo dnf remove -y kmod-nvidia-latest-dkms nvidia-driver-cuda
hash -r; command -v nvidia-smi || echo absent
bash provision-gpu-worker.sh
```

Esperado: entra la rama de instalación (kernel-devel, DKMS, driver), `modprobe
nvidia`; si `nvidia-smi -L` falla, el script termina pidiendo reinicio; tras
reinicio, una nueva ejecución continúa por la rama de driver presente.

## 3. Simulación de reinicio (sin reiniciar la máquina real sin autorización)

```bash
# Simula un arranque limpio de la sesión del usuario:
sudo loginctl terminate-user "$USER"   # requiere que otro admin abra sesión o consola
# O, en su defecto, comprobar la configuración de linger y la unidad:
loginctl show-user "$USER" -p Linger
systemctl --user cat clearml-agent.service
```

Esperado: `Linger=yes` (lo dejó `sudo loginctl enable-linger "$USER"`), unidad
`enabled`; tras el reinicio del host (autorizado en ventana de mantenimiento)
el servicio arranca sin login y la cola aparece en ClearML.

## 4. Validación de la concesión de GPU

```bash
nvidia-smi --query-gpu=index,uuid --format=csv,noheader
GPU_IDS=9 CDI_GPU=9 bash provision-gpu-worker.sh   # debe fallar
```

Esperado: `GPU_IDS asks for index 9, not present (host GPUs: 0 1)` (o los
índices reales), exit ≠ 0, sin tocar el sistema.

## 5. Fallo de `.env` malicioso

```bash
printf 'CLEARML_API_SERVER=http://x\nX=$(touch /tmp/pwn)\n' > .env
bash provision-gpu-worker.sh
ls /tmp/pwn   # no debe existir
```

Esperado: `.env:2: X contains shell metacharacters ($ or backtick); rejected`;
`/tmp/pwn` no se crea.

## Cobertura automatizada (sin host)

`tests/provision-test.sh` valida los puntos 4 y 5 y el contrato del script
(`bash tests/provision-test.sh`). Los puntos 1–3 quedan como ejecución física en
la máquina autorizada.
