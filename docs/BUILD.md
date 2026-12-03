# Сборка из исходников

Нужны Windows 10/11 (x64), установленный Rust (`rustup`) и NSIS 3 — только для
установщика.

## Браузер

```bash
rustup default stable
cargo build --release
```

Готовый файл: `target\release\velocity.exe`.

## Установщик

```bash
makensis /DVERSION=0.1.32 /DBIN_DIR=target\release installer\velocity.nsi
```

Номер версии в команде должен совпадать с `Cargo.toml`: тесты репозитория
(`tests/release_metadata.rs`) проверяют это.

## Проверки перед коммитом

Полный набор описан в [TESTING.md](TESTING.md). Коротко:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```
