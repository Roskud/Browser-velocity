# Технический долг и открытые риски

Что известно, но не исправлено или не проверено, — с причиной и тем, что
нужно, чтобы закрыть пункт. Ограничения, видимые пользователю, подробно
описаны в [LIMITATIONS.md](LIMITATIONS.md), риски безопасности — в разделе
«Что остаётся риском» [SECURITY.md](SECURITY.md); здесь — взгляд
разработчика. Пункт вычёркивается, только когда исправление проверено.

## Ограничения движка (Chromium через CEF)

- **Нет API «есть ли у страницы несохранённые данные»** и «держит ли она
  соединение (WebSocket, загрузку на сервер)». Ввод текста определяется
  сценарием в самой странице (`src/tabs/unsaved_input.js`). Он проверяет поля
  в открытых деревьях Shadow DOM и во вложенных документах того же источника.
  Ему недоступны закрытые деревья и фреймы других источников. После потери фокуса
  проверяются редакторы с ролью `textbox` и `contenteditable="plaintext-only"`.
  Текст, заранее заполненный сайтом в таких редакторах, также удерживает вкладку.
  Другие редакторы `contenteditable` без фокуса могут остаться незамеченными. Выбранные
  файлы в доступных полях `input[type=file]` защищают вкладку от автоматической
  выгрузки. Если скрипт очистил поле и продолжает отправку в фоне, браузер
  не видит такую передачу.
- **Нет восстановления истории «назад/вперёд»**: после перезапуска вкладка
  помнит только адрес — CEF не умеет вернуть странице её историю.
- **Нет приостановки страницы целиком** (как `TrySuspend` у WebView2):
  фоновые вкладки засыпают по таймерам и выгружаются.
- **Нет выбора видеоадаптера**: только ключ `--disable-gpu` целиком.
- **Загрузки принадлежат движку**: после аварийного завершения браузера
  продолжить их нельзя. Файлы по записанным путям при восстановлении не
  удаляются: они могли быть заменены после сбоя; остатки незавершённых
  загрузок при необходимости удаляются пользователем вручную.
- **Расширения ставятся через скрытую страницу `chrome://extensions`**
  (`src/webview/cef/extensions.rs`): у CEF нет API установки расширений в
  профиль. Включение, выключение и ограничение сайтами — через ту же
  страницу.
- **Вкладки в режиме Chrome только когда работает расширение**: при
  включении первого расширения вкладки создаются заново (страницы
  загружаются ещё раз), иначе расширение их не видит. Режим Chrome
  нужен API `chrome.tabs`; в простое он не дороже (самотест
  `idle_with_extensions_allowed`).
- **Свои окна Chrome у расширений** (`chrome.tabs.create`,
  `chrome.windows.create` фоновой страницы) движок создаёт сам: браузер
  прячет их, открывает их адрес вкладкой в том же сетевом контексте, а
  пустые закрывает (`src/webview/cef/mod.rs`, `SecondaryClient`).
- **Окна расширений** (`chrome.windows` из страниц расширения) даёт
  Velocity, через свою страницу-мост в расширении
  (`src/extensions/windows.rs`, `src/app/shell/extension_windows.rs`). У каждого сетевого
  контекста свой мост. Для прокси он работает, пока есть вкладки или
  окна расширений этого контекста.

## Архитектура

- **Один прокси на весь движок**: CEF запускает все контексты в одном
  процессе с одним прокси. Это «входная дверь» шлюза
  (`src/proxy/front.rs`): каждое соединение называет свой контекст и
  секрет этого запуска (407 Basic), служебные процессы расширений узнают
  их из «затравочной» страницы `velocity-front.invalid`.
- **CEF работает в потоке окна** (внешний насос сообщений): долгая работа
  в обработчике события браузера задерживает и страницы. Создание вкладки
  не ждёт движка (самотест: меньше миллисекунды).
- **`panic = "abort"`** в выпуске: нарушение инварианта завершает браузер.
  Оставшиеся `unwrap`/`expect` в рабочем коде — только на константах;
  новые места разбора внешних данных должны возвращать ошибку, а не
  паниковать.
- **Крупные модули**: `app/shell/selftest.rs`, `webview/host_cef.rs`,
  `webview/cef/view.rs`, `proxy/service.rs`, `browser/window.rs` и
  `browser/events.rs`. Разбиение не нужно само по себе, но новые функции
  стоит выносить в подмодули, как уже сделано с `window/passwords.rs` и
  `window/recovery.rs`.
- **Песочница CEF на Windows (`no_sandbox: 1`)**: в `src/webview/cef/mod.rs`
  песочница Chromium отключена (`no_sandbox: 1`). Включение требует отдельного
  проектирования загрузки sandbox helper / `cef_sandbox.lib` в Windows-сборке
  и проверки дочерних процессов в CI.
- **Ограничение всплывающих запросов внешних схем**: выполнено —
  `ExternalPromptLimiter` из `src/security/url_policy.rs` подключён в
  `src/browser/events.rs` (скользящее окно по источнику, более строгий лимит
  для запросов без действия пользователя).

## Отсутствующие проверки

- **Нет замеров с 50–100 вкладками и длительных сеансов** (часы, дни):
  самотест измеряет 20 вкладок с маленькими локальными страницами в
  течение нескольких секунд ([PERFORMANCE.md](PERFORMANCE.md), «Двадцать
  вкладок»), дюжину вкладок, открытых разом (их процессы завершаются с
  ними), и — где есть сеть — настоящие тяжёлые сайты (Википедия, YouTube,
  GitHub, Reddit) по одному, а с расширениями из Chrome Web Store —
  Википедию, которую затемняет Dark Reader. Каждый прогон самотеста
  падает, если браузер хоть раз не отвечал 2 с и дольше
  (`the_browser_never_stood_still`).
- **Выгрузка при нехватке памяти** проверена самотестом с подставленным
  показанием памяти, а на машине, где памяти действительно мало, — нет
  (docs/PERFORMANCE.md, «Когда памяти мало»).
- **Linux dev-оболочка** (`linux-dev-shell`) в CI не собирается; её код
  проверяется только при ручной сборке.
- **Сбой `the_browser_never_stood_still` в CI run `50865016932` (v0.4.6) —
  подтверждено исправленным в v0.4.7**: на видимом запуске v0.4.6
  `navigate_to_web_page` занял `2993 мс`, а `"the engine's work"` заблокировал
  поток окна на `2263 мс`. В официальном релизе **v0.4.7** (run `51143267593`,
  коммит `e79eb2c3`, все 5 задач **GREEN**, публикация `2026-12-22T19:41:53Z`)
  шаг `the_browser_never_stood_still` прошёл без зависаний как в прогоне
  `default` (`ok: true`, `86` шагов), так и в прогоне `with-extensions`.
- **Нестабильный сбой `ad_rules_block_paths_and_hide_elements` в push CI run
  `51248543084` (v0.4.8, коммит `01bbfdc`) — подтверждено исправленным в
  `232f103` (`52011837188`)**: в `4d71843` добавлен cache-busting для `/ok`,
  ограничение до 1 in-flight `eval_with_result` и ожидание `shield=off`. На
  коммите `232f103` шаг 20 (`Install, run the installed browser, uninstall`)
  и все 6 задач CI/CEF прошли **GREEN**.
- **Снижение CPU в простое после браузинга (`232f103`, `52011837188`)**:
  разделение `app.waker` и `engine_waker` (`UserEvent::EnginePump`),
  коалесценция `IMMEDIATE_WAKE_QUEUED`, ограничение `on_schedule_message_pump_work(0)`
  до `16 мс` (`≤60 Гц`) и пропуск холостых `app.pump()` на `WindowEvent::Moved`
  снизили `idle (at rest after browsing)` с `5 312 мс` (`106.2%`) до
  **`1 281 мс` (`25.6%`)** (`browser 3 328 → 625 мс`, `utility 859 → 94 мс`,
  `extension 141 → 47 мс`, `gpu 0 мс`), `asked for` с `4 358` до **`660 / 10 с`**,
  пик watchdog `total` с `12 233` до **`1 351`**, `WM_CLOSE` — `466 мс`.
- **Замечание в v0.4.7 CI job `157944446396` (`with-extensions`)**:
  точное сообщение `::notice::`:
  `the run that installs the user's extensions to keep reported failures after their step (see above)`
  (код выхода `1`, шаг намеренно неблокирующий). Единственный упавший шаг —
  `real_sites_load_without_a_stall` (`news.ycombinator.com expected page content missing`,
  `8237 мс` при `208 мс` в `default`). Предупреждения `ERR_FILE_NOT_FOUND` в
  `proxy:1` (`fmmliiphiglhdmpjfebmbciodpjgdede`, `ibkahgjibcgblceeiaigjmlnfffighmj`)
  исправлены в `v0.4.8` (`51bbb0b`: синхронизация движка перед удалением папки
  расширения и ограниченный повтор при `ERR_FILE_NOT_FOUND`), а миграция всех
  7 workflow на Node.js 24 завершена в `5952706`/`51bbb0b`.
- **Подпись настоящим сертификатом** ещё не выполнялась: в CI проверяется
  одноразовым самоподписанным сертификатом на копиях файлов; выпускаемые
  сборки остаются неподписанными.
- **Установка из Microsoft Edge Add-ons** проверена на синтетических данных,
  не на настоящем пакете.
- **Перенос из Edge, Яндекс Браузера, Opera, Brave, Vivaldi, Firefox** на
  настоящих установках не запускался (только на профилях в их раскладке).
- **Ручной прогон на компьютерах с разными видеокартами, драйверами и
  масштабом экрана** не проводился.

## Улучшения, которые стоит сделать

- (В `main`, `v0.4.7`) Безопасность, отчёты, обновления и выпуск:
  - `scripts/prepare-release.py` берёт `LICENSES-THIRD-PARTY.txt` напрямую из
    проверенного портативного ZIP (устраняет расхождение CRLF/LF и SHA-256 с
    `update-manifest.json`), добавлен регрессионный тест в
    `scripts/test-release-packaging.py`.
  - `.github/workflows/ci.yml`: отказ при несовпадении SHA-256 архива NSIS 3.13
    (fallback только при ошибке загрузки); `platforms.yml`: явные
    `permissions: contents: read`; `cef-codecs.yml`: убран мёртвый шаг с
    необъявленным `inputs.variables`.
  - `.github/workflows/perf-stress.yml` и `scripts/perf-bench.py`: ручной
    (`workflow_dispatch`) стенд масштабирования вкладок (`1..200`), циклов и
    длительного прогона (30 мин / 1 ч / 3 ч+) со сбором метрик дерева процессов.
  - `src/report/mod.rs` и `commands.rs`: очистка многословных имён
    пользователей и токенов `Bearer`/секретных полей, безопасное по границам
    символов Unicode-сравнение без учёта регистра, чтение журнала в фоновом
    потоке.
  - `src/security/vault.rs`: проверка `u32::try_from` вместо `as u32` при
    подготовке DPAPI-блоба; `src/security/url_policy.rs`: `ExternalPromptLimiter`
    подключён в `src/browser/events.rs`.
  - `tools/report-relay/worker.mjs`: заголовок `Движок` вместо `WebView2`,
    потоковая проверка размера тела по UTF-8 байтам; `site/app.js`: проверка
    префикса `browser_download_url`.
  - `installer/velocity.nsi`: рекурсивная очистка `*.velocity-old` до глубины 3
    (с пропуском reparse points) при удалении, в пару к `src/update/delta.rs`.
  - `src/update/*`: потоковая загрузка установщика в файл (`fetch_update_to_file`),
    журнал отката дельта-обновлений с сохранением журнала при неполном `undo()`,
    удаление повреждённого журнала с предупреждением и возвратом `false`,
    удаление чужого файла не выполняется при ошибке создания в `commands.rs`.
    Проверка отсоединяемой подписи Ed25519 (`verify_release_signature_opt` /
    `fetch_sums_signature_if_configured`) подключена во всех путях загрузки, но
    `RELEASE_SIGNING_PUBLIC_KEY` остаётся `None` — релизы пока **не подписаны**.
  - Стабильность, CEF, прокси и интерфейс: синхронный `delta::recover_interrupted()`
    при запуске, резервные копии и карантин БД с уведомлением `infobar.db_recovered`,
    выделенный рабочий поток `velocity-data-gc`, очистка зависших коллбэков
    `evals`/`devtools` (`drain_stale_callbacks`), откат при ошибке `SetSites`,
    `TitleWriteDebouncer`, `ProxyService::on_network_change()`, исправление
    `guard_cef_gateway_dns`, `webrtc_guard.js`, `rutube.js`/`youtube.js`,
    ограничение IPC в рендерере, маппинг разрешений CEF 158, подсказки
    переполнения меню (`windows_more`/`proxies_more`), `aria-activedescendant`
    и обратная связь при копировании заметок.
  - Stability Sprint (`src/update/{delta,commands}.rs`): `cleanup()` пропускает
    удаление `*.velocity-old` и staging, пока на диске остаётся невосстановленный
    журнал отката; `recover_interrupted()` пишет предупреждение и возвращает
    `false` при неполном откате; `free_old_name()` ограничен `MAX_OLD_COPIES = 1024`
    и использует `symlink_metadata`; `mark_failed()` пишет атомарно;
    `install_by_delta()` удаляет staging, если цикл событий закрыт до отправки
    задачи.
  - Выпуск `v0.4.9` (`72405d3`, run `52019035161`, публикация
    `2026-12-26T23:53:02Z`, `5` артефактов, **5/5 GREEN**): подтверждены
    снижение CPU в простое в 4,1 раза (`232f103`), исправление
    `ad_rules_block_paths_and_hide_elements`, волны оптимизации и защиты
    (200 вкладок, `N+1`, WHATWG URL policy, `perf-bench.py` v2 + 13 тестов,
    VLESS/Hy2 zeroization, ZIP/CRX/импорт, supervisor/platform/tray/watchdog,
    UI perf/a11y и тест метаданных workflow).
  - **Официальный выпуск `v0.5.0`** (`2ca719d01e6a7777b720d3cdbaac154ab41af963`,
    run `52136510978`, публикация `2026-12-27T18:04:10Z`, `5` артефактов,
    **5/5 GREEN**): включены волны `[wave-v050-1..3]` (паритет
    `prepare-release.py` с `delta::safe_path()`, проверка имён команд в
    `check-ipc-args.py`, редактирование `[IPv6]:port`, харденинг импорта кук и
    SNSS, `O(N+M)` дедупликация кук, `test-perf-bench.py` `24` теста OK),
    миграция горячих путей в Rust (`docs/RUST-MIGRATION.md`), стенд циклов
    закрытия вкладок (`scripts/perf-bench.py`), проекты
    [CEF-SANDBOX.md](CEF-SANDBOX.md) и [UPDATE-SIGNING.md](UPDATE-SIGNING.md).
    Шаг `Sign checksums when provisioned` прошёл как no-op; сборки остаются
    **неподписанными** (`RELEASE_SIGNING_PUBLIC_KEY = None`, без Authenticode).
  - **Официальный выпуск `v0.5.1`** (опубликован `2026-12-27T20:40:00Z`):
    вошли волны `[wave-v051-1..5]` — `Migration 22` (`7,6×`/`49×` на синтетике),
    `downloads::recent` PK seek, `notes::add` `2,3×`, поэтапная отрисовка
    `proxy.js`/`bookmarks.js`, потоковый поиск по `5 000` паролям, zero-alloc
    ядро/прокси/расширения, редактирование `Basic`/`Token`/`Digest` в отчётах,
    отказ при конфликтующих дубликатах в `SHA256SUMS.txt`, `symlink_metadata` в
    `delta.rs`/`supervisor/windows.rs`/`extensions/windows.rs`, валидация
    `instance.rs`, `Shared::drain_evals()`, фикс `ChromeHeight` `NaN`/
    `stale_error_page_for()`, атомарные пакеты настроек, карантин `-journal` и
    потоковый SHA-256 в `prepare-release.py`/`sign-release.py`. Сборки остаются
    **неподписанными** (`RELEASE_SIGNING_PUBLIC_KEY = None`, без Authenticode).
  - **Официальный выпуск `v0.5.2`** (`44729a2e8356cae9dc7aea0c509aab1e4c43ba1c`,
    опубликован `2026-12-29T20:35:49Z`): вошли 25 коммитов Codex
    (`9ed5d92..06759be` — дельты `proxy.state` `wire: 1`, виртуализация `proxy.js`,
    фильтрация `downloads`/`history`/`bookmarks` и отложенные панели `extensions`),
    намеренное удаление владельцем предпросмотра ссылки и открытия через прокси
    из контекстного меню (`5fbb2ee`), и волны `[wave-v052-1..4]` (`history/mod.rs`,
    `cef/ipc.rs`, `cef/view.rs`, `bookmarks/view.rs`, `app/instance.rs`,
    `report/mod.rs`, `update/delta.rs`, `compact_icons()`, `should_apply_zoom()`,
    `prepare-release.py`/`sign-release.py` и `9` новых Playwright-тестов). Сборки
    остаются **неподписанными** (`RELEASE_SIGNING_PUBLIC_KEY = None`, без Authenticode).
  - Выполнено к **`v0.8.0`** (обновлено от состояния `v0.5.3` / `v0.7.0` @ `522bf536`):
    - В `v0.5.4`–`v0.7.0` закрыты краш `FedCm` (`cef#4373`), синхронизация
      медиа-разрешений с Chromium `HostContentSettingsMap`, штатный
      `DesktopMediaPicker` для `RuntimeStyle::CHROME` вкладок, перенос Smart
      Selection на Rust, подключение `proxy.presets` / `proxy.parse_line`,
      сортировка/дубликаты закладок, `history.top_sites`, `history.delete_host`
      и экспорт/импорт настроек.
    - В `v0.8.0` добавлены `SITE_MUTE_KEY`, отмена удаления закладок/папок,
      сброс отдельных секций настроек, `privacy.lists_changed` (удалён
      4-секундный опрос), `history.changed`, меню очистки загрузок по статусам
      и периодам, `copyable_url`/`finalizing`, `TabReport.crashed`,
      `passwords.generate` и локальный аудит `passwords.audit`.
    - Остаётся в планах: `TabGroup` (v0.9.0), `platform::pick_open_file` для
      больших HTML/CRX/JSON-файлов, `getDisplayMedia` на вкладках Alloy
      (зафиксировано в `LIMITATIONS.md`), CEF Windows Sandbox (`CEF-SANDBOX.md`)
      и подпись сборок (`RELEASE_SIGNING_PUBLIC_KEY = None`, без Authenticode).
    См. `docs/RUST-MIGRATION.md` (разделы 11–16).
- (Сделано на CEF: 20 фоновых вкладок открываются за 10 мс потока окна —
  представления создаются, не дожидаясь движка.)
- (Сделано в 0.1.52: самотест проверяет по журналу сети самого движка, что
  при включённом прокси движок не разрешает имена сам —
  `proxied_tab_looks_up_no_names_itself`.)
