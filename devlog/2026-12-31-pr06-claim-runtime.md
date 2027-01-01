# 2026-12-31 — PR06 reserva de intento y control local

- Claim usa transacción + `SKIP LOCKED`; un solo intento abierto por worker y
  job. La oferta caduca a 60s; al expirar se libera la reservación y el job
  vuelve a `WAITING_FOR_RESOURCES` si seguía en `QUEUED`.
- Start/lease están fences por `generation`; el worker sale del certificado
  mTLS, no de headers.
- Rust valida la obligación (`validate_obligation`) antes de crear el
  contenedor y confirma `start` en Ventero antes de `start_attempt` local.
