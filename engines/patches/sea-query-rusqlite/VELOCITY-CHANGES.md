# sea-query-rusqlite 0.8.0 — изменения Velocity

Это crate `sea-query-rusqlite` 0.8.0 из crates.io (проект SeaQL, лицензия
MIT OR Apache-2.0, авторы указаны в `Cargo.toml`), подключаемый через
`[patch.crates-io]`. Servo берёт его для запросов к SQLite.

Изменена одна строка `Cargo.toml`: rusqlite `0.38` → `0.43`. Код не менялся.
Зачем — `engines/patches/SQLITE.md`.
