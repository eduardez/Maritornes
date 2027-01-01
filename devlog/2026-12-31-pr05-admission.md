# 2026-12-31 — PR05 admisión admin

- Endpoint `POST /api/v1/jobs` distingue admin (`jobs:launch:admin`) vs
  contribuidor. Admin exige Origin same-site, MFA TOTP e Idempotency-Key;
  sin secreto MFA configurado solo pasa el modo dev auto-admin.
- `admission_hash` se guarda dentro de `manifest_json` para detectar reuso de
  la misma Idempotency-Key con otro payload (409), porque el esquema sólo
  tiene la columna única `idempotency_key`.
- Plantilla `golfo-v1` aprobada en seed; resolución por nombre+version y
  digest fijo.
