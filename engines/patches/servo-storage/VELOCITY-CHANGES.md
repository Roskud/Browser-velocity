# servo-storage 0.8.0 — изменения Velocity

Это crate `servo-storage` 0.8.0 из crates.io (проект Servo), подключаемый через
`[patch.crates-io]`. Он остаётся под лицензией MPL-2.0 (заголовки файлов
сохранены); изменения Velocity помечены в коде комментариями «Velocity:».

1. `Cargo.toml`: rusqlite `0.38` → `0.43`, код не менялся. Программа может
   слинковать только одну копию SQLite (`links = "sqlite3"`), а браузер хранит
   свои данные через rusqlite 0.43 (`engines/patches/SQLITE.md`).
2. `storage_thread.rs`, `new_storage_threads`: хранилища приватного просмотра
   не получают папку профиля. Web storage — в памяти; client storage,
   IndexedDB и Cache API — во временной папке, которая удаляется при остановке
   движка. Раньше приватные хранилища писали в ту же папку на диске, что и
   обычные.
3. `storage_thread.rs`, `lib.rs`: `velocity_partition_storage_threads` —
   хранилища одного сетевого раздела браузера в его папке
   (`engines/patches/servo-constellation/VELOCITY-CHANGES.md`, пункт 3).
