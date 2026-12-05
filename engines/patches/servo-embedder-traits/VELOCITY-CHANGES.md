# servo-embedder-traits 0.8.0 — изменения Velocity

Crate `servo-embedder-traits` 0.8.0 из crates.io (проект Servo), MPL-2.0;
изменения помечены комментариями «Velocity:».

1. `lib.rs`: поле `NewWebViewDetails::is_private` — приватный WebView
   (см. `engines/patches/servo/VELOCITY-CHANGES.md`).
2. `lib.rs`: поле `NewWebViewDetails::velocity_partition` — сетевой раздел
   WebView (`engines/patches/servo-constellation/VELOCITY-CHANGES.md`,
   пункт 3).
