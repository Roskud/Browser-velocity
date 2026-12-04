# servo-storage 0.8.0 — изменения Velocity

Это crate `servo-storage` 0.8.0 из crates.io (проект Servo), подключаемый через
`[patch.crates-io]`. Он остаётся под лицензией MPL-2.0 (заголовки файлов
сохранены).

Изменена одна строка `Cargo.toml`: rusqlite `0.38` → `0.43`. Код не менялся.

Зачем: программа может слинковать только одну копию SQLite (`links = "sqlite3"`),
а браузер хранит свои данные через rusqlite 0.43. Servo 0.8.0 требует 0.38
(servo-net, servo-storage, sea-query-rusqlite), и вместе они не собираются.
Подробности — `engines/patches/SQLITE.md`.
