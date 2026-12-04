# Velocity на Servo — расширения

Ведёт агент B (см. issue #16). План работ — docs/SERVO.md.

WebView2 запускает расширения Chrome сам (`src/extensions/engine.rs`). В Servo
расширений нет совсем: Velocity на Servo запускает их своим runtime. Его часть,
не зависящая от движка, — `src/extensions/runtime`; браузер на WebView2 её не
использует.

## Что уже есть в runtime (с юнит-тестами)

| Модуль | Что делает |
|---|---|
| `patterns` | match patterns как в Chrome: `<all_urls>`, `*.host`, порты, `file:`, путь с запросом |
| `content_scripts` | какие скрипты и стили из `content_scripts` идут в какой кадр: `run_at`, `all_frames`, `exclude_matches`, `include/exclude_globs`, `world: MAIN` |
| `storage` | `chrome.storage.local/sync/session`: `get` (ключ, список, объект умолчаний, всё), `set`/`remove`/`clear` со списком изменений для `onChanged`, `getBytesInUse`, квоты `sync`; хранение в JSON-файле расширения |
| `messaging` | `runtime.sendMessage`, `tabs.sendMessage` (вкладка или кадр), первый ответ — отправителю, «никто не ответит», порты `connect`/`postMessage`/`disconnect`, закрытие портов со вкладкой |
| `tabs` | `tabs.query` (активная, текущее и последнее окно вызывающего, `windowId: -2`, шаблоны адресов, заголовок, состояние), `tabs.Tab` без адреса для расширения без права, проверка `create`/`update` (только веб-страницы и свои страницы расширения) |
| `i18n` | `chrome.i18n.getMessage`: цепочка локалей, плейсхолдеры, `$1..$9`, `@@extension_id`, `@@ui_locale`, bidi |
| `access` | права расширения: API из `permissions`, сайты из оставленных пользователем host-шаблонов, `activeTab`, видимость адреса вкладки, приватные окна |

## Что Servo 0.8.0 даёт для расширений (по исходникам)

- **Свои схемы адресов.** `ServoBuilder::protocol_registry` и
  `ProtocolRegistry::register` (`servo-net`, `protocols/mod.rs`). Запрещены только
  `http`, `https`, `chrome`, `about`, поэтому `chrome-extension://<id>/…` браузер
  может отдавать сам: файлы расширения из его папки. `is_secure()` даёт
  безопасный контекст, `is_fetchable()` — `fetch()` своих файлов.
  **Не проверено:** какое origin получат такие адреса (url даёт непрозрачное
  origin для неизвестных схем). От этого зависят `localStorage` и IndexedDB
  страниц расширения. Это первое, что нужно проверить, когда появится бинарник
  на Servo.
- **Внедрение скриптов.** `UserContentManager` (`add_script`, `add_stylesheet`)
  на WebView — путь для content scripts и для объекта `chrome` в них.
  **Не проверено:** можно ли выбрать момент (`run_at`) и изолированный мир.
  Изолированного мира content scripts, как в Chrome, в Servo, по всей видимости,
  нет. Тогда content scripts идут в мир страницы, и это отличие от Chrome нужно
  описывать честно.
- **Скрытые страницы.** WebView можно создать без показа (`hide()`,
  программная отрисовка), например для фоновой страницы расширения.
- **Service worker.** Есть, но экспериментальный и выключен по умолчанию
  (`dom_serviceworker_enabled: false`).

## Фон расширения (background)

- **MV2 background page:** скрытый WebView со страницей
  `chrome-extension://<id>/<page>` или с собранной из `background.scripts`.
- **MV3 service worker:** запускать его как service worker Servo рано
  (выключено по умолчанию, экспериментально). План: скрытый WebView со
  служебной страницей `chrome-extension://<id>/_velocity/background.html`.
  Она загружает скрипт worker'а как классический скрипт (или модуль для
  `"type": "module"`) и даёт минимальные заменители окружения worker'а: `self`,
  `importScripts` (по очереди, синхронно в порядке вызова), `registration`,
  `skipWaiting`, `clients` — ровно то, что нужно расширениям, без имитации
  остального. Отличие от Chrome (там нет `window` и DOM): описать в отчёте
  pre-release.
- Жизненный цикл: в Chrome MV3-фон засыпает. Velocity на Servo держит его
  запущенным, пока расширение включено (проще и надёжнее), и пересматривает
  это, если это обойдётся заметной памятью.

## JS-часть API

Объект `chrome` (и `browser`) для страниц расширения и content scripts —
отдельный файл, который внедряется через `UserContentManager`. Вызовы идут в
Rust через мост страницы (этап 3 агента A, `velocity://` и JS→Rust), ответы
приходят обратно. Пишется после того, как в main появится этот мост.

## Чего нет и что не заявляется

- Совместимость с Chrome не заявляется без проверки на конкретных расширениях.
  Для проверки нужны их файлы (например, Signal Skip) — их нужно запросить у
  пользователя.
- `webRequest` с блокировкой, `declarativeNetRequest`, `nativeMessaging`,
  `debugger`, `identity` — пока нет. Их место и порядок — после базовых API.
