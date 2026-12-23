## Descripción

<!-- Qué hace este PR y por qué es necesario -->

## Tipo de cambio

- [ ] 🐛 Bug fix
- [ ] ✨ Nueva funcionalidad
- [ ] 💥 Breaking change
- [ ] 📚 Documentación
- [ ] 🔧 Refactoring / performance
- [ ] 🔒 Seguridad
- [ ] 🧪 Tests

## Subsistemas afectados

- [ ] `vmm` — VMM Rust (KVM directo, sin QEMU)
- [ ] `cni` — plugin CNI
- [ ] `microseg` — micro-segmentación
- [ ] `drs` — Distributed Resource Scheduler
- [ ] `storage` — VSAN / vVols
- [ ] `livemig` — live migration
- [ ] `gpu` — GPU / MIG
- [ ] `backups` — copias de seguridad (`api/src/backup*.rs`)
- [ ] `ui` — Dashboard React
- [ ] `install` — proceso de instalación
- [ ] `docs` — documentación

## Checklist

- [ ] Tests añadidos / actualizados
- [ ] `cargo clippy` sin warnings
- [ ] `cargo fmt` aplicado
- [ ] Documentación actualizada (si aplica)
- [ ] CHANGELOG actualizado (si es feature o fix)
- [ ] No hay secretos ni credenciales en el código
- [ ] El módulo kernel compila en kernel 6.6+
- [ ] Los programas eBPF validan con `bpftool prog load`

## Cómo testear

<!-- Pasos concretos para verificar el cambio -->

```bash
# Ejemplo:
cargo test -p caiman-drs
```

## Screenshots / logs (si aplica)
