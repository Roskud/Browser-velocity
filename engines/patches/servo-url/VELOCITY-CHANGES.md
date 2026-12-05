# servo-url 0.8.0 — изменения Velocity

Это crate `servo-url` 0.8.0 из crates.io (проект Servo), подключаемый через
`[patch.crates-io]`. Он остаётся под лицензией MPL-2.0 (заголовки файлов
сохранены); изменения Velocity помечены в коде комментариями «Velocity:».

Изменён один файл, `origin.rs`:

- Адреса схем из `VELOCITY_TUPLE_ORIGIN_SCHEMES` (сейчас только
  `chrome-extension`) получают origin (схема, хост), как у расширений в
  Chrome: `chrome-extension://<id>`. Без этого `url` даёт любой незнакомой
  схеме непрозрачный origin, а Servo создаёт новый при каждом вычислении.
  Страница расширения тогда не совпадала по origin даже со своими файлами:
  модули с `crossorigin`, `fetch` своих файлов и `localStorage` не работали.
- Такой origin — безопасный контекст (`is_potentially_trustworthy`), как в
  Chrome.
- Строка origin — `chrome-extension://<id>`, без порта.

Разные расширения — разные хосты, значит, разные origin. Веб-страницы
по-прежнему видят файлы расширения только из `web_accessible_resources`
(`src/extensions/runtime/resources.rs`).

Проверка: `engines/servo-netcheck`, проверка
`extension_pages_have_their_own_origin`.
