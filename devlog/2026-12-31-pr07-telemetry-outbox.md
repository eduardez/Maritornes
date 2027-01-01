# 2026-12-31 — PR07 telemetría y outbox

- Eventos entran por lote mTLS al nodo dueño; la fila de `outbox` nace en la
  misma transacción que `metric_events`, así un corte de red no pierde nada.
- El exportador usa `FOR UPDATE SKIP LOCKED`; si ClearML falla, la fila queda
  pendiente y el error en `payload.last_error`. Con ClearML sin configurar no
  se marca nada como procesado.
- Finish es idempotente por `generation` y libera la reserva activa del worker.
- Aceptación e2e contra ClearML real queda manual: sin credenciales/entorno
  ClearML aquí; los tests cubren la parte DB y el comportamiento fail-closed.
