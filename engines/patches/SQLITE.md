# Одна SQLite на программу

Браузер хранит данные через rusqlite 0.43 (`libsqlite3-sys` 0.40). Servo 0.8.0
берёт rusqlite 0.38 (`libsqlite3-sys` 0.36) в трёх crate: `servo-net` (дисковый
кеш), `servo-storage` (localStorage, IndexedDB) и `sea-query-rusqlite`.
`libsqlite3-sys` объявляет `links = "sqlite3"`, поэтому в одной программе может
быть только одна его версия: Servo и библиотека браузера вместе не собираются.

Решение: эти три crate подключаются через `[patch.crates-io]` с rusqlite 0.43.
Код не менялся, только версия в `Cargo.toml`; сборка проверена на Linux
(Servo 0.8.0 + библиотека браузера). Работа localStorage и IndexedDB на
rusqlite 0.43 проверяется в `engines/velocity-servo`.

Почему Servo не входит в корневой `Cargo.toml` (feature браузера): Cargo.lock
один на workspace и включает и необязательные зависимости. Servo (через
`mozjs_icu_collator`) закрепляет ICU `~2.1.1`, и стабильная сборка WebView2
получила бы ICU 2.1 вместо 2.4 (разбор адресов, IDNA). Поэтому программа на
Servo — отдельный crate `engines/velocity-servo` со своим Cargo.lock; стабильная
сборка его не видит.
