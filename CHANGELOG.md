# История версий

Раздел версии попадает в описание её выпуска на странице Releases. Две
скрытые строки в его начале — `<!-- highlight-ru: … -->` и
`<!-- highlight-en: … -->` — главное изменение версии: его показывает сайт.

## 0.9.0

<!-- highlight-ru: Арктическое оформление, поиск по вкладкам и удобное выделение в истории -->
<!-- highlight-en: Arctic design, tab search and easier history selection -->

- **Оформление.** Обновили значок Velocity, панель вкладок и внутренние страницы. В настройках внешнего вида появился цвет «Арктический». Выбранный ранее цвет сохранится. На новой вкладке можно посмотреть фон перед выбором.
- **Вкладки.** Нажмите Ctrl+Shift+A и листайте результаты клавишами Page Up и Page Down. В поиске видны текущая вкладка и номер результата. Очистка списка закрытых вкладок теперь требует подтверждения.
- **Адресная строка.** В подсказках подсвечивается введённый текст. Щелчок правой кнопкой мыши больше не открывает сайт.
- **История.** Выбранные строки подсвечиваются, а панель действий остаётся под рукой при прокрутке. Esc снимает выделение. Повторный щелчок по частому сайту снимает фильтр.
- **Закладки и загрузки.** Удалённая закладка больше не появляется снова после сброса поиска. Всплывающая панель и страница загрузок одинаково показывают прогресс, без округления до 100% до получения последнего байта.
- **Узкие окна и клавиатура.** Перестроили фильтры и кнопки в узких окнах. После удаления записи можно продолжить работу с соседней строкой с клавиатуры.

## 0.8.0

<!-- highlight-ru: Глушение сайта, отмена удаления и аудит паролей -->
<!-- highlight-en: Site mute, bookmark undo, list push and password audit -->

- **Постоянное отключение звука сайта (`SITE_MUTE_KEY`):** в `src/browser/commands.rs`, `src/app/shell/{state,services,mod}.rs`, `src/browser/{events,window}.rs`, `src/browser/handlers/{tabs,ui}.rs` и `src/history/mod.rs` добавлено постоянное глушение звука на домен (переключается из контекстного меню вкладки `tabs.mute_site`, применяется при навигации и создании вкладок в не-приватных окнах, сбрасывается при полной очистке истории).
- **Отмена удаления закладок и папок (`bookmarks.restore`):** `remove_with_snapshot()` и `restore_snapshot()` (`src/bookmarks/mod.rs`) сохраняют всё удалённое поддерево и порядок внутри savepoint (ограниченный стек отмены до 10 записей на `Core`); на `velocity://bookmarks` показывается тост с кнопкой «Отменить».
- **Сброс отдельной секции настроек (`settings.reset_section`):** в `src/settings/mod.rs` добавлена явная карта ключей по секциям (`general`, `appearance`, `tabs`, `downloads`, `privacy`, `advanced`) без `proxy_*` и `newtab_note`, атомарный обработчик и кнопки «Сбросить этот раздел» в `velocity://settings`.
- **Push-события вместо опроса и синхронизация истории:** `privacy.state` теперь сразу включает `lists`, а `rebuild_filter`/`fetch_lists` рассылают `privacy.lists_changed` — удалён 4-секундный таймер `scheduleListsPoll()` из `privacy.js`. Частичная очистка и точечные удаления истории теперь рассылают `history.changed` во все обычные окна.
- **Загрузки, пароли, производительность и профили:** исправлена фильтрация составных расширений (например, `.tar.gz`) и добавлен `clear_range_for_mode()` (`src/downloads/mod.rs`); в `downloads/view.rs` добавлены `copyable_url` (без логина/пароля и `data:`/`blob:`) и `finalizing`, а в `downloads.js` одиночная кнопка очистки заменена меню по статусу и периоду. В `src/passwords/` добавлены `strength_score()`, генератор `passwords.generate` и полностью локальный аудит `passwords.audit` без утечки открытых паролей. В `src/performance/` добавлен счётчик `TabReport.crashed`, убран неиспользуемый `views` и выставлен `kind: "host"`. В `src/profiles/mod.rs` предвычислена контрастная палитра `palette()`.
- **Документация:** зафиксировано ограничение `getDisplayMedia` на вкладках Alloy в `docs/LIMITATIONS.md`, актуализирован `docs/TECHNICAL_DEBT.md`, уточнён `docs/FEATURES.md` (Link Peek по Shift/Alt vs удалённые пункты контекстного меню `5fbb2ee`) и добавлен §16 в `docs/RUST-MIGRATION.md`. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.7.0

<!-- highlight-ru: Rust-вычисления, дубликаты закладок, топ-сайты и бэкап -->
<!-- highlight-en: Rust Smart Selection, bookmarks tools, top sites & backup -->

- **Перенос вычислений на Rust (`v0.7.0`, `docs/RUST-MIGRATION.md` §15):**
  - **Умное выделение (`src/browser/selection.rs`, `src/browser/window/peek.rs`):** полный рекурсивный парсер арифметики `evaluate()` и конвертер физических величин `convert()` (8 категорий, с фиксом смешанного регистра `Kb`/`Mb`/`Gb`/`Tb` для бит против байт) перенесены из `smart.js` на Rust и приходят прямо в снимке `SELECTION_POPUP` (`math` / `units`); JS оставляет только локальное форматирование `Intl.NumberFormat`.
  - **Менеджер прокси (`ui/js/pages/proxy.js`, `src/proxy/import.rs`):** наконец подключены серверные команды `proxy.presets` и `proxy.parse_line` из `v0.6.0` (с сохранением предупреждения `pm.paste.unsupported` для `socks4`/`socks4a` в `import.rs` и безопасным восстановлением текста при нераспознанной строке).
  - **Загрузки (`src/downloads/view.rs`, `src/browser/handlers/data.rs`):** устаревшая карта WebView2 `interrupt_reason_<n>` перенесена в Rust (`normalize_error()`); не-фильтрованная ветка `downloads.list` теперь тоже отдаёт `downloads::view::row` (с `file_name`, `source_hidden`, `badge`, `retryable`); `overlay/main.js` и `downloads.js` переведены на серверный `item.retryable` и исправлен сброс скорости `rates.track(item)` после `patchBytes`.
- **Новые функции для пользователей:**
  - **Закладки (`src/bookmarks/mod.rs`, `bookmarks.js`):** сортировка папки (`bookmarks.sort`: по имени А–Я/Я–А, по адресу, по дате, папки всегда сверху) и поиск/удаление дубликатов (`bookmarks.duplicates` + `bookmarks.remove_many` с выбором предпочтения панели закладок и защитой корневых папок).
  - **История (`src/history/mod.rs`, `history.js`):** удаление всех посещений домена (`history.delete_host`) из меню строки и панель часто посещаемых сайтов (`history.top_sites`, переиспользует ранее не подключённый `history::top_sites`) с быстрым фильтром по домену.
  - **Загрузки (`src/downloads/mod.rs`, `downloads.js`):** кнопка «Повторить неудачные» (`downloads.retry_failed`), фильтр состояния в `downloads.clear` (`clear_by_state_for_mode`) и точный DB-флаг `has_finished` (кнопка очистки больше не скрывается при >101 активной загрузке).
  - **Закрытые вкладки (`src/browser/handlers/tabs.rs`, `src/ui/tab_popup.rs`, `src/history/picker.rs`):** в поиске вкладок (`Ctrl+Shift+A`) теперь доступны все `25` недавно закрытых вкладок (вместо обрезки на `10`) и кнопка «Очистить закрытые» (`tabs.clear_closed`).
  - **Резервная копия настроек (`src/browser/handlers/data.rs`, `settings.js`):** экспорт и импорт настроек в JSON (`settings.export` / `settings.import`, без `proxy_*` и `newtab_note`, с валидацией и атомарным сохранением в SQLite savepoint).
- **Исправления гонок и ошибок:**
  - **Профили (`src/app/shell/state.rs`, `src/browser/handlers/system.rs`, `profiles.js`):** добавлен `global_db_then` — `profiles.rename`/`set_color` больше не мутируют `core.profile` оптимистично до записи в SQLite; добавлены атомарная команда `profiles.update` и событие `profiles.changed` для синхронизации открытых окон; исправлено сравнение пробелов и защита от пустой палитры цветов.
  - **Конфиденциальность (`privacy.js`):** убран устаревший дубль `DEFAULT_MANAGEABLE_PERMS` (8 из 15) и fallback для `is_proxied`; исправлены 3 гонки (`permUi.reqSeq`/таймер при сбросе фильтра, проверка `current === "permissions"`, повторная проверка `reloadDirty` после `await`).
  - **История и производительность (`history.js`, `bookmarks.js`, `performance.js`):** отмена debounce поиска при смене `mode`, защита `deleteSelected` от сброса списка во время диалога, пропуск лишнего `bookmarks.view` при поиске и исправленная коллизия ключей строк для двух одинаковых GPU (`performance.js`).
  - Полный паритет переводов (`en=2437 ru=2447 uk=2447 miss=0 bad_ph=0`), `check-ipc-args.py` — **189 команд, 0 подозрительных**. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.6.0

<!-- highlight-ru: Демонстрация экрана и крупный перенос ядра на Rust -->
<!-- highlight-en: Screen sharing picker and major Rust core migration -->

- **Демонстрация экрана (`getDisplayMedia`):** ранее перехватчик в `webview/cef/view.rs` отклонял **все** запросы `screen` / `screen_and_microphone`, даже на обычных вкладках в стиле Chrome (когда включены расширения — они работают в `RuntimeStyle::CHROME`). Теперь для `RuntimeStyle::CHROME` (включая popup-окна через `set_chrome_style`) на `http`/`https` вкладках при `same_origin` запрос передаётся штатному пикеру Chromium **`DesktopMediaPicker`** с выбором монитора, окна или вкладки, опцией системного звука, отменой и кнопкой остановки. На вкладках Alloy (`!chrome_style`) и в cross-origin `iframe` сохраняется безопасный отказ с уведомлением `permission.screen_unavailable`.
- **Крупный перенос логики прокси и маршрутизации на Rust (`src/proxy/`):**
  - Добавлен новый модуль **`src/proxy/presets.rs`** и команда `proxy.presets` — единый каталог готовых списков (`PRESET_GROUPS`), список `GEMINI_SHARED`, `site_key`, `split_sites`, `unique_domains`, `gemini_shared_hosts` и `merge_ids` с проверкой через `rules::parse_patterns`.
  - В **`src/proxy/import.rs`** добавлен канонический парсер одиночных строк **`parse_single_line`** и команда `proxy.parse_line`, переиспользующие `model::normalize_host` и `ProxyKind::parse` (отклоняют `socks4`/`socks4a`, IPv6 zone-ID и чисто числовые хосты).
  - **`proxy/service.rs::explain`** теперь возвращает `pattern_first` и `pattern_count` через `rules::rule_patterns`, убирая клиентский поиск и разбор `\n` в `ui/js/pages/proxy.js`.
  - **`proxy/service/countries.rs::country_state`** отдаёт структурированное поле `pool_target: { subscription_id, code }` для пулов провайдера.
  - **`proxy/vless/h2link.rs`**: исправлена гонка при раннем серверном отказе (`CancelOnDrop.armed = false` при ошибке `send_bytes`), чтобы `downlink` всегда дочитал HTTP 403/404/502 и передал `on_fault` роутеру для failover.
- **Атомарные пакеты настроек, очистка JS и единые источники истины:**
  - Добавлена команда **`settings.set_many`** (`src/browser/handlers/data.rs`, `src/security/ipc.rs`) поверх `Settings::with_many` и единого SQLite savepoint с проверкой прав на каждый ключ; **`resetLook()`** (14 ключей) и **`setMemoryMode()`** (3 ключа) в `settings.js` переведены на атомарный вызов с обратной совместимостью.
  - В `settings_payload` добавлен `newtab_widgets` (`NEWTAB_WIDGETS`), в `onboarding.state` — `is_vpn_key` (`kind.is_key()`), в `privacy.state` — `diagnostics.is_proxied` (`ProxyMode::is_proxied()`), в `tab_popup::search` — заранее распарсенный `host` (`navigation::host_of`, убирает `new URL()` в поиске по вкладкам), в `favicons.changed` — канонический `site_key` (используется в `bookmarks.js` и `newtab.js`).
  - Из `ui/js/pages/extensions.js` удалена дублирующая таблица `OPTIONAL_WARNINGS` (-49 строк; предупреждения приходят напрямую из `src/extensions/permissions.rs::project`). Обновлён `docs/RUST-MIGRATION.md` (раздел 14). *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.8

<!-- highlight-ru: Видимые микрофоны в Discord и таблица разрешений -->
<!-- highlight-en: Real microphones in Discord and permissions table fix -->

- **Микрофоны и камеры в Discord Web / WebRTC:** исправлена причина, по которой после нажатия «Разрешить» сайт видел только `Default` без реальных микрофонов (`Fifine`, гарнитуры и др.). Ранее постоянные решения `microphone` и `camera` сохранялись только в `velocity.db` и не зеркалились в `HostContentSettingsMap` (`MEDIASTREAM_MIC` / `MEDIASTREAM_CAMERA`) Chromium/CEF, из-за чего `navigator.mediaDevices.enumerateDevices()` скрывал реальные устройства и их названия. Теперь постоянные решения синхронизируются с не-приватными `RequestContext` CEF при запуске (подхватывая уже сохранённые правила) и при каждом изменении (`Разрешить` / `Запретить` / `Забыть` / `Сбросить`), не затрагивая приватные окна и одноразовые запросы.
- **Диагностика медиаразрешений:** в `webview/cef/view.rs` добавлено debug-логирование `requested_permissions` и `origin` в `on_request_media_access_permission`.
- **Страница `velocity://privacy/permissions`:** исправлено наложение зелёного бейджа «Разрешено» под кнопками «Запретить» и «Забыть» (`display: flex` перенесён с `<td>` на внутренний `<div class="perm-actions">`, для `.table-wrap` включён `overflow-x: auto`). Добавлен регрессионный тест геометрии в `ui-tests/tests/privacy.spec.js`. *Демонстрация экрана в CEF 158.0.7 Alloy по-прежнему безопасно отклоняется из-за отсутствия выбора источника окна/экрана в публичном API CEF; сборки не подписаны (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.7

<!-- highlight-ru: Устойчивые прокси, быстрый sync и защита PiP -->
<!-- highlight-en: Resilient proxy tunnels, faster sync and PiP guard -->

- **Прокси, VPN и восстановление после сна:** в `proxy.delete` сброс `proxy_active_id`, `proxy_rotation` и `proxy_failover` перенесён строго после успешного удаления из SQLite; в `proxy.key_add` сохраняются пулы балансировщика Xray при первом добавлении подписки (`observed_xray_pools`); в `proxy/store.rs` сопоставление ключей на общем `(scheme, host, port)` ускорено с O(K²) до O(K) с точным сохранением правил уникальности; в `vless/ws.rs` добавлен `WatchOnDrop` для немедленной отмены `downlink` при сбросе клиента (без поломки штатного half-close) и регрессионный тест; при смене сети или выходе из сна `Router::mark_all_tunnels_stale()` помечает старые/полуоткрытые туннели для закрытия рипером без обрыва активных загрузок.
- **Расширения и загрузка пакетов:** в `extensions/windows.rs` (`wants_windows`) файлы точек входа из `manifest.json` (`service_worker`, `scripts`, `default_popup`, `options`) сканируются в первую очередь — крупные расширения не теряют поддержку окон при достижении лимита обхода; в `extensions/package.rs` на Windows добавлена проверка `FILE_ATTRIBUTE_REPARSE_POINT` (junction/mount points); в `extensions/store.rs` проекция `list_cards` не читает тяжёлые JSON-поля (`assessment`, `sites`) для свёрнутых карточек, а проверка удаления использует `store::exists` (`SELECT EXISTS`); в `extensions/sync.rs` убраны O(N×M)-сканы (`HashSet`/`HashMap`); в `extensions.js` загрузка файлов переведена с целого `file.arrayBuffer()` на потоковое чтение кусками `file.slice(...).arrayBuffer()`.
- **Ядро, CEF, загрузки, пароли и интерфейс:** в `webview/cef/view.rs` `Waiting::Permission` запоминает и повторно сверяет origin главной страницы перед `ACCEPT` (защита от выдачи разрешения новому сайту при навигации), а `on_load_start` главного фрейма сразу освобождает устаревшие `eval_with_result`; в `settings` добавлен `Settings::with_many` (один JSON round-trip вместо N при пакетных изменениях и сбросе настроек); в `passwords.export` запись CSV и `sync_all()` вынесены с потока SQLite с сохранением точного типа `passwords::Error`; в `update/delta.rs` папка `.velocity-update/` сохраняется только при транзиентной ошибке `DeltaError::Io` (повреждённые/подменённые файлы по-прежнему удаляются); в `downloads::list_filtered` фильтрация сканирует только `(id, url, path)` и догружает полные записи через `json_each`; в `tabs/unsaved_input.js` защищены от выгрузки вкладки с Picture-in-Picture и активным `<video>`; в `settings.js` добавлено подтверждение `minutes()` по Enter, замена побайтового `Blob` на `TextEncoder`, учёт `app_bound`/`unreadable` при импорте cookies и компактное переключение VOT по `base: list.revision`; в `bookmarks.js` устранена гонка `load()` с отложенным поиском; все 3 Rust-вызова уведомлений переведены с `"error"` на `"danger"`. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.6

<!-- highlight-ru: Безопасные разрешения, прокси и фиксы CEF -->
<!-- highlight-en: Safer permissions, resilient proxy and faster Core -->

- **Безопасность и точность медиаразрешений (CEF 158 Alloy):** убран небезопасный автозахват `--enable-media-stream`, введены явные запросы микрофона, камеры и PTZ с привязкой к запрашиваемому фрейму и top-origin, изолированы разрешения приватных окон, транзакционная запись парных решений `camera_and_microphone` / `camera_and_ptz` в SQLite и синхронизация сброса уведомлений с живыми контекстами CEF (отложенные запросы в других окнах отзываются только после успешной записи). Демонстрация экрана в CEF 158.0.7 Alloy пока безопасно отклоняется с понятным уведомлением `permission.screen_unavailable` из-за отсутствия `desktop source ID` / пикера в публичном API CEF. В `scripts/media-qa/media.html` добавлены проверки `getSupportedConstraints()` и PTZ.
- **Прокси, VPN и маршрутизация:** в `vless/conn.rs` исправлено ошибочное экранирование `host:port` как `[example.com:8443]`; в `vless/h2link.rs` добавлена мгновенная отмена `downlink` при закрытии вкладки (без зависших задач до 60 с и ложных отказов здорового прокси); в `hysteria2/client.rs` добавлен счётчик `answer_timeouts`, закрывающий мёртвую разделяемую QUIC-сессию после 2 последовательных таймаутов; в `vless/subscription.rs` ограничен первый запрос `Velocity-Browser` по `FALLBACK_AGENT_TIMEOUT`; убраны O(N²)-сканы в `router.rs` (`retest_on_demand`) и `service/countries.rs` (`finish_country_check`).
- **Расширения и безопасность пакетов:** нормализованы конечные точки в wildcard-доменах (`*.com.`, `*.co.uk.`) в `extensions/permissions.rs`; проверка размера `manifest.json` (2 МиБ) в `extensions/package.rs` стала регистронезависимой (`MANIFEST.JSON`); `manifest::parse_json` (с BOM и комментариями) переиспользован в `commands.rs` и `windows.rs` с ограничением размера; в `reply_with_list` возвращается `revision` (переключения не сбрасываются на полный список) и исправлено `checked_add(1)` → `wrapping_add(1)`; `extensions.check_updates` больше не прерывает всю проверку при сбое одного расширения; в `extensions.js` сохраняется точный элемент фокуса/выделения при переключении, добавлен `data-action="site-mode"` и обновлён `max_bytes` (256 МиБ).
- **Ядро, SQLite, обновления и интерфейс:** в `storage/migrations.rs` сохранены ошибки повреждения SQLite при pre-migration backup для штатного восстановления; в `tabs/unsaved_input.js` превышение лимита в 5 000 элементов теперь безопасно сохраняет вкладку от выгрузки; `history::favicons_of` переведён на единый `json_each(?1)` без вымывания 64-слотового `prepare_cached` LRU и исправлена свёртка `ё→е` в `suggest`; `passwords::add` использует `SELECT EXISTS` без лишней расшифровки секрета; `update::fetch_delta` выходит сразу при `planned.is_empty()`; в `webview/cef/view.rs` добавлен null-guard в `preference_facts` и перенесены политики навигации/меню/фильтров файлов в Rust Core; в `ui/js/` устранены гонки `indexedSearch` (3× загрузка каталога настроек), `settings.reload()`, `privacy.checkDirectAddress()`, обновлены ключи кэша `fitToolbar`/`placeToast`, добавлен алиас тостов `"error" → "danger"`, очистка `aria-activedescendant` и исправлен тест `toolbar_tabs` (`capture: u8`, 10 полей). *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.5

<!-- highlight-ru: Микрофон, наушники, камера и управление разрешениями сайтов -->
<!-- highlight-en: Microphone, headphones, camera and site permissions -->

- **Поддержка микрофона, наушников (вывод аудио) и камеры (Discord, Google Meet, Telegram Web и др.):** в `SWITCHES` (`src/webview/cef/mod.rs`) добавлен флаг `--enable-media-stream` (без `--use-fake-ui-for-media-stream` — сайты по-прежнему явно запрашивают разрешение у пользователя). Исправлена критическая ошибка в `src/webview/host_cef.rs`, где для всех запросов CEF передавалось `user_initiated: false`, из-за чего браузер молча отклонял **все** запросы на уведомления (`notifications`). Также подключена реальная проверка настройки `block_notification_requests` в `src/browser/events.rs`.
- **Полноценная логика разрешений сайтов на Rust:** в `src/privacy/permissions.rs` добавлены `MANAGEABLE_KINDS`, `is_valid_origin()`, `normalize_origin()`, `remember_kinds_for()`, `is_settable_kind()`, `for_origin()`, `summary_counts()` и `filter_and_sort()`. Комбинированный запрос `camera_and_microphone` теперь запоминает обе записи (`camera` и `microphone`), а демонстрация экрана (`screen` / `screen_and_microphone`) остаётся одноразовой. `Core::remember_permission()` / `cache_permission()` проверяют корректность origin и в памяти; добавлены команды `privacy.permissions_query`, `privacy.permission_set` и `privacy.permissions_clear` (с запретом сохранения/сброса из приватных окон), а `privacy.site_state` возвращает разрешения текущей вкладки.
- **Управление разрешениями в Настройках, на странице Конфиденциальности и из адресной строки:** в `velocity://settings` (раздел «Конфиденциальность») добавлена прямая ссылка на «Разрешения сайтов». Страница `velocity://privacy/permissions` получила добавление правила вручную (например, `discord.com`), поиск и фильтрацию на стороне Rust, переключение «Разрешить / Запретить», сброс всех разрешений с подтверждением и подсказку о системных настройках микрофона/камеры Windows. В попапе замка в адресной строке (`site_info`) теперь сразу видны разрешения текущего сайта с быстрым переключением и отзывом. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.4

<!-- highlight-ru: Исправлен вылет при входе через Google / Pinterest -->
<!-- highlight-en: Fixed crash on Google / Pinterest sign-in (FedCM) -->

- **Исправлен критический вылет браузера при входе в аккаунт (Pinterest, Google One-Tap и др.):** отключена функция `FedCm` в `DISABLED_FEATURES` (`src/webview/cef/mod.rs`) в качестве защиты от известного бага CEF 158 в Alloy-режиме (`chromiumembedded/cef#4373`), где `AlloyTabInterface::GetBrowserWindowInterface()` возвращает `nullptr` и вызывает аварийное завершение процесса на UI-потоке при запросе FedCM (`navigator.credentials.get({ identity: ... })`). Теперь сайты используют стандартный рабочий OAuth-вход. Добавлен модульный тест `disabled_features_keep_alloy_crash_guards`, закрепляющий защиту для `GlicActorUi` и `FedCm`. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.3

<!-- highlight-ru: Сохранение картинок, перевод меню и плавный UI -->
<!-- highlight-en: Save image, full menu i18n and smoother UI -->

- **«Сохранить изображение как…» и «Копировать изображение»**: исправлено сохранение картинок через контекстное меню для `http`/`https`, `data:` и `blob:` (включая регистронезависимые `DATA:`/`BLOB:`/`HTTPS://` и перенаправления) строго в сетевом контексте вкладки без обхода прокси. При пустом или `application/octet-stream` MIME сохраняются безопасные расширения изображений (`.jpg`, `.png`, `.webp`, `.gif`, `.avif`, `.svg`, `.ico` и др.), а исполняемые по-прежнему получают `.bin`; закрытие вкладки теперь корректно завершает ожидающие запросы сохранения (`fail_all_image_saves()`), отмена меню не показывает ложную ошибку, а копирование в буфер обмена работает и когда `GetActiveWindow()` возвращает `NULL`.
- **Локализация контекстного меню (RU/UK/EN)**: проверены и доведены все `35` ключей `page_menu.*` (`page_menu.save_image_as`, `page_menu.copy_image`, `error.clipboard_failed` и стандартные пункты CEF) во всех трёх языках без утечки английских строк и с корректным отображением в `overlay/main.js`. Пункты предпросмотра ссылки и открытия ссылки через прокси по-прежнему намеренно отсутствуют (`5fbb2ee`).
- **Плавность интерфейса и снижение нагрузки (`[wave-v053-1..2]`)**: добавлено `rAF`-объединение прокрутки ленты вкладок (`scheduleUpdateTabScroll()`), кэширование `REDUCED_MOTION`/`START_ALIGNED`, очистка наблюдателей/таймеров на `pagehide` в `proxy.js` и `bookmarks.js`, немедленное отображение кнопки очистки в `find.focus`, защита от `TypeError` в поиске по меню без `.label`, сброс `seconds_left` и проверка конечных положительных значений скорости/оставшегося времени. В Rust добавлено кэширование `last_rect` и `InvalidateRect(..., false)` в `status_bubble.rs`, кэширование `last_region` в `UiView`, пропуск лишних `mark_dirty()` и `set_muted()`, быстрый путь пустого `StatusText`, перенос учёта watchdog в активную ветку и пропуск перезаписи неизменённого сеанса в SQLite (`IS NOT excluded.data`).
- **Прокси, SQLite и планировщик проверок (27 коммитов `44729a2..3201e17`)**: раздельные очереди и резервирование ID проверок прокси с перезапуском при смене сети (отменённые сетью таймауты не портят `last_check` и надёжность), отзываемые токены Windows-уведомлений сети, отслеживание потоков Hysteria 2 с ленивым `has_slots()`, общий снимок здоровья пулов, единый `json_each(?1)` в `proxy/subscriptions.rs`, статические SQL-строки в `bookmarks/mod.rs`/`downloads/mod.rs`, `prepare_cached` для `startup_favicons()`, и заимствованные строки хранилища при экспорте паролей.
- **Безопасность, стабильность и волны 4–5 (`[wave-v053-3..5]`)**: добавлена защита от NTFS-junction (`FILE_ATTRIBUTE_REPARSE_POINT`) в `update/delta.rs`, отсечение списков фильтров только по границе строки, отложенная генерация пар шаблонов в `privacy/plan.rs`, `Cow` fast path в `security/url_policy.rs::scheme_of()`, однопроходный `clip()` и обратное сканирование логов с расширенными `SECRET_KEYS` в `report/mod.rs`, проверка `tab.zoom` на конечность и защита от `\\` в поиске по вкладкам (`tab_search_filters()`). Поддержка MV3-расширений с `"service_worker": "./bg.js"` и ограниченное чтение заголовка обёртки (`extensions/windows.rs`), `symlink_metadata` в `extensions/store.rs` и `cef/widevine.rs`, защита пользовательского ввода в `browser/infobars.rs` при дубликатах `prompt`/`login`, ограничение всплывающих меню при выходе якоря за нижний край экрана (`browser/layout.rs`), `safe_scale()` для DPI и пропуск `set_outer_position()` при resize (`extension_windows.rs`), блокировка инъекции `Host:` в `vless/ws.rs`, проверка `MAX_HEAD` и таймаут 5 с в `proxy/front.rs`, пропуск перезаписи неизменённых строк в `settings`/`passwords` и `pagehide`-очистка в `newtab.js`/`performance.js`. Исправлены тесты `report/mod.rs`, `extensions/package.rs` и `tabs/session.rs` по итогам CI `357379f`. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.2

<!-- highlight-ru: Дельта-обмены IPC, виртуализация и усиление ядра -->
<!-- highlight-en: IPC deltas, virtualized lists and hardened core -->

- **Масштабирование больших профилей (25 коммитов `9ed5d92..06759be`)**: добавлены опциональные дельта-снимки `proxy.state` (`wire: 1`, 4 базы сравнения, битовые маски флагов), постраничный `proxy.filter` (окна до `500`), виртуализация групп строк по `40` в `proxy.js` для списков `>360`, фильтрация `downloads.list` на потоке БД с подсказками `known` (до `512` ID/отпечатков), группировка/нечёткий поиск `history.query` с переносом строк вне потока окна и точечным удалением узлов, курсорная пагинация закладок (`after` + `offset`, сброс HTML-импорта по `512` записей), отложенные панели разрешений расширений (`expanded`/`details`) и `extensions.set_enabled` с патчем состояния. Обратная совместимость старых вызовов сохранена; живые замеры и полный прогон Windows CEF CI ещё предстоят.
- **Изменение контекстного меню ссылки (`5fbb2ee`)**: по решению владельца из контекстного меню ссылки намеренно убраны пункты «Предпросмотр ссылки» и «Открыть ссылку через прокси» (включая список профилей и переход в менеджер); сам менеджер прокси и маршрутизация не изменены.
- **Аудит и исправления `[wave-v052-1]`**: исправлена ошибка компиляции `src/history/mod.rs` (`usize: FromSql` → проверяемый `i64`), отклонённые пустые строки `CefString` в `cef/ipc.rs` (`bounded_utf16()`), сброс кэша `shared.placed` при reparent и ранние проверки `closed` в `cef/view.rs`/`host_cef.rs`, пагинация закладок по курсору без `offset` в `bookmarks/view.rs`, `Zeroizing` для буферов чтения и энтропии токена в `app/instance.rs`, сохранение соседних полей JSON для `"cookie"`/`"set-cookie"` в `report/mod.rs`, предупреждения при заблокированном откате журнала в `update/delta.rs`, отбрасывание пустых фавиконок в `compact_icons()` и null/delta-проверки в `proxy.js`, `bookmarks.js`, `history.js`, `extensions.js`, `downloads.js`.
- **Оптимизация и защита `[wave-v052-2]`**: устранены лишние аллокации и копирования в `privacy/commands.rs` (без клона `custom_rules` и метаданных списков, `prepare_cached`), `performance/{mod,gpu}.rs` (насыщающая арифметика `/proc`, `0X` hex), `widgets.rs` (фильтрация управляющих символов и `NaN`/`<0`), `proxy/{download,subformat}.rs` и `proxy/vless/conn.rs` (zero-copy `uplink`/`downlink`, `Zeroizing`), `profiles/mod.rs`, `migration/{cookies,firefox,mod,extensions}.rs` (обнуление `Zeroizing<Vec<u8>>` на месте при расшифровке cookies), `passwords/{export,import}.rs` (запрет управляющих символов, экранирование `\t`), `settings/mod.rs`, `browser/{infobars,layout}.rs`, `browser/window/{passwords,recovery}.rs`, `webview/{net_log,icons,main_response}.rs`, `extensions/{package,webstore,windows,engine}.rs`, `ui/js/lib/*` и `settings.js`. В `scripts/prepare-release.py` добавлен отказ от симлинков в `dist/` и потоковая сверка SHA-256 `velocity.exe`; `scripts/sign-release.py` падает при неполной паре переменных ключа.
- **Стресс- и регрессионные тесты `[wave-v052-3]`**: добавлена проверка диапазона `should_apply_zoom()` в `browser/events.rs`, тесты 200 вкладок/сеансов/SQLite `-journal` и частичных сбоев миграции, `scheme.rs`/`extensions.rs`/`host_cef.rs`, `router`/`gateway`/`upstream`/`hysteria2`/`vless`, `privacy/{filter,plan}`, `security/{url_policy,vault}`, `test-release-packaging.py` (`31` тест OK), `test-perf-bench.py` (`25` тестов OK) и `9` новых Playwright-тестов для виртуализации и дельта-обменов. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY = None`, Authenticode отсутствует).*

## 0.5.1

<!-- highlight-ru: В 49× быстрее SQL, ленивые списки и защита ядра -->
<!-- highlight-en: 49x faster SQL, chunked lists and hardened core -->

- **База данных и масштабирование (Migration 22)**: добавлены индексы `favicons_updated`, частичный `bookmarks_items_created` и перестроенный `history_visits_time` (на синтетических таблицах `10 000` строк в Python `sqlite3 3.49.1`: `startup_favicons` `14,13 → 1,87 мс`, `bookmarks::count` `0,57 → 0,10 мс`, частый `bookmarks::search` `3,93 → 0,08 мс`, без `TEMP B-TREE`; редкий поиск без совпадений `1,07 → 2,46 мс`). Переписаны `downloads::recent()` (поиск по `INTEGER PRIMARY KEY` вместо скана таблицы), `notes::add()` (очистка `IN ... OFFSET 1000` — `510,74 → 222,93 мс` / `2,3×`), потоковый поиск по `5 000` паролям (`store.rs` без лишних аллокаций), пакетный `csv.rs`/`import.rs`, `bookmarks::move_to()` без перезаписи неизменённых позиций и экспорт `bookmarks/html.rs`.
- **Интерфейс больших списков и тонкий JS**: поэтапная отрисовка больших списков через `DocumentFragment` и `IntersectionObserver` с кнопкой «Показать ещё» в `proxy.js` (порции по `120`, выбор всех строк по полному набору `displayedProfiles`) и `bookmarks.js` (`200`, авторасширение до `focusAfterLoad`), пакетная подгрузка одного дня в `history.js`. Убраны лишние `JSON.stringify`, переборы DOM и повторное создание `Set` в `settings.js`, `extensions.js` и `newtab.js`.
- **Zero-alloc маршрутизация, прокси и расширения**: устранены лишние аллокации и `Vec` в `proxy/router.rs` (`pick_next()`), `proxy/gateway.rs`, `proxy/front.rs`, `proxy/rules.rs` (`is_loopback_destination()` с IPv6/точкой/регистром), `proxy/subformat.rs`, `proxy/download.rs`, `extensions/package.rs` (`is_reserved_device()`, `safe_path()`), `extensions/windows.rs` (`glob_matches()`), `privacy/plan.rs`, `handlers/data.rs` и `ui/suggestions.rs`. Исправлена утечка пакетов в `track_checks()` (`service/manager.rs`), `finish_country_check()` и `country_ids()` (`O(Pools + M)`), атомарные savepoint в `subscriptions.rs` (`remember`/`delete`) и `LEFT JOIN` в `list()`.
- **Стабильность CEF, окон и импорта**: в `webview/cef/view.rs` добавлены `Shared::drain_evals()` (будит ожидающие `eval_with_result()` при перезапуске/закрытии рендерера) и `Shared::closed`, в `cef/extensions.rs` — fail-closed `Job::evaluate()` и `Drop for Removal`, в `icons.rs` — привязка паузы к origin и запрет `<?xml-stylesheet` в SVG. Исправлены `ChromeHeight::take_report()` (отклонение `NaN`/`±Inf`), `stale_error_page_for()` (пустой host), `Tab::proxy_id()`, `on_settings_changed()` (ленивый `ui_config()`), `peek_to_tab()` и `list_windows()`. Добавлены первые модульные тесты `src/migration/firefox.rs` (циклы папок, дубликаты корней, обрезка отрицательных счётчиков).
- **Безопасность, отчёты и CI**: устранена утечка учётных данных `Basic`/`Token`/`Digest` и коротких `Bearer` в `report/mod.rs` (плюс проверка `is_char_boundary`), `published_checksum()` отклоняет конфликтующие дубликаты в `SHA256SUMS.txt`, `delta::plan()` и `supervisor/windows.rs` проверяют `symlink_metadata`, `instance.rs` отклоняет невалидный порт/токен и симлинки. В `perf-bench.py` сохраняются частичные `samples`/`close_ms` и `teardown_error` при сбое остановки браузера; `tests/release_metadata.rs` закрепляет гейты `ci.yml` и `perf-stress.yml`.
- **Волны 4–5 (горячие пути Rust, CEF, прокси, SQLite и UI)**: добавлены атомарные пакеты настроек (`onboarding.apply`, `newtab.set_widgets`), `WeakMap`-кэши поиска в `settings.js`, diff-guard на тулбаре `chrome/main.js`, ограниченный top-K `merge_closed_tabs()`, чанки `SQL_CHUNK = 500` и фикс `move_to()` с разрежёнными позициями в `proxy/store.rs`, однопроходный `apply_settings()`, zero-alloc в `events.rs`, `window.rs`, `status_bubble.rs`, `passwords.rs`, `suggestions.rs`, `tab_popup.rs`, `jump_list.rs`. Карантин `-journal` sidecar-файлов, уникальный temp-файл `pid+seq` в `create_pre_migration_backup()`, `zeroize` для отбрасываемых cookies и буферов авторизации прокси, регистронезависимые флаги безопасности и `Zeroizing` `parse_id` в `vless/link.rs`, потоковый `sha256_file` и проверка симлинков в `update/delta.rs`, `prepare-release.py`, `sign-release.py`. Устранена первопричина флака попапа `uBlock Origin Lite` в `selftest.rs`, добавлен батчинг `clear_data()` и очистка `Pending` при закрытии в `host_cef.rs`/`cef/view.rs`, исправлены опрос/WebRTC/каретка/кнопка очистки в `privacy.js`, добавлены +10 новых Playwright-тестов и десятки модульных и fault-injection тестов. *Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY` не задан, Authenticode отсутствует).*

## 0.5.0

<!-- highlight-ru: Общие иконки Arc, быстрый Rust-поиск и −74% IPC -->
<!-- highlight-en: Shared Arc icons, Rust search and 74% smaller IPC -->

- **Совместное владение favicon и компактный IPC**: `Core::favicons` и `Tab::favicon` переведены на `Arc<str>` (200 вкладок на 10 хостах по 32 КиБ: `6,55 МБ → 328 КБ`), добавлена ленивая группировка иконок для новой вкладки, закладок и поиска по вкладкам (`omnibox.query` дедуплицирует иконки после лимита выдачи).
- **Менеджер прокси, поиск вкладок и паролей на Rust**: индексирование прокси по 7 полям, фильтрация/сортировка, подсчёт проверок, пересчёт затронутых стран и пулов, компактные снимки (`500` прокси: `297 КБ → 77 КБ`, `2 000`: `1,19 МБ → 308 КБ`; одиночная проверка: `317 Б`). Поиск вкладок (`Ctrl+Shift+A`) вынесен в отдельный Rust-поток с ограниченной очередью и возвратом стабильных ID (`15,5 КБ → 912 Б` на 256 вкладках); поиск сохранённых паролей перенесён в поток БД (лимит `200`). Выбор, проверка и группировка расширений при импорте перенесены в Rust.
- **Масштабирование, стабильность и ядро (3 волны SWARM)**: ускорены `TabStrip` (`push_mru()` без лишних сканов на 256 вкладках), `ToolbarTabs` (in-place `clone_from()`), `remember_in_favicon_cache()`, `context_menu`, `navigation` (zero-alloc `Cow`), `proxy/router` и `proxy/subscriptions` (`O(N)` вместо `O(N²)`, clamp интервала `1..=744 ч`). Пакетное кэширование SQLite-запросов (`prepare_cached`), атомарный `INSERT ... RETURNING` для ярлыков, защита от `i64::MAX`, сбоев миграции и циклов папок.
- **Безопасность и сеть**: полное обнуление секретов (`Zeroizing`) в `ws`/`grpc`/`vision`/`tester`/`subformat`/`link`, строгий `Transfer-Encoding`/`Content-Range`/fingerprint/IPv6 разбор, защита `cef/view.rs` (`ProcessId::RENDERER`, `MAX_MESSAGE_BYTES`), `cef/ipc.rs` (`ValueType`), `cef/scheme.rs` (`try_update`), zero-alloc `privacy/filter.rs` и лимиты SNSS при импорте.
- **Тестирование, упаковка и документация**: стенд `perf-bench.py` с измерением циклов закрытия вкладок и бюджетами утечек/задержек (`24` теста), `test-release-packaging.py` (`27` тестов), проект включения песочницы Windows CEF (`docs/CEF-SANDBOX.md`), подготовка опциональной Ed25519-подписи обновлений (сборки остаются неподписанными, пока `RELEASE_SIGNING_PUBLIC_KEY` равен `None`), полировка `profiles`, `settings`, `newtab` и `proxy`.

## 0.4.9

<!-- highlight-ru: В 4× меньше CPU в простое, защита прокси и БД -->
<!-- highlight-en: 4x lower idle CPU, faster SQL, stronger security -->

- **Производительность и плавность**: снижена нагрузка на CPU браузера в простое после просмотра страниц в 4,1 раза (`5 312 мс → 1 281 мс`, подтверждено на `232f103`) за счёт ограничения частых тактов CEF (`16 мс`), выделенного `engine_waker` и исключения лишних проходов цикла событий. Устранены задержки при перетаскивании окна и «залипание» перетаскивания (`pointer_state()`).
- **Поиск, история и 200+ вкладок**: убрано дублирование иконок в `history.query` и `omnibox.query`, `history::fold()` переведён на один проход, устранены запросы `N+1` в экспорте закладок/паролей и недавних загрузках. `Settings::save_all()`, `args<T>()`, `TabStrip` и `engine::descendants()` оптимизированы для работы с 200 вкладками; в `scripts/perf-bench.py` v2 добавлены `p50/p95/p99`, линейный анализ утечек и 13 модульных тестов.
- **Стабильность и восстановление**: исправлен нестабильный сбой самотеста `ad_rules_block_paths_and_hide_elements` (уникальный URL `/ok` против `MemoryCache` и один активный `eval_with_result`), сохранение резервных копий `.velocity-old` при неполном откате дельта-обновлений, обработка `DatabaseLocked`/коррупции при миграции, атомарная запись `profile.json`, защита от сбоев при создании профилей и перетаскивании/завершении процесса (`Ctrl+C`/logoff).
- **Безопасность, сеть и расширения**: закрыт обход разбора схем URL по WHATWG (ведущие управляющие символы и `\t`/`\n`/`\r`), усилены проверки портов/дубликатов в обновлениях, `safe_path()` (зарезервированные имена Windows), ограничение чтения хвоста журнала (`2 МБ`) и строгая проверка URL issue в отчётах, обнуление секретов VLESS/подписок (`Zeroizing`), экранирование IPv6 и строгие проверки `Content-Length`/chunked/varint. Усилена защита ZIP/CRX, импорта данных (защита от symlink и переполнения дат), `.mjs`-расширений и WebRTC guard.
- **Интерфейс и доступность**: сокращены пересборки DOM на страницах `performance`, `extensions`, `downloads`, `bookmarks` и `proxy`, добавлено кэширование `Intl.DisplayNames`/`Intl.NumberFormat`, расширены `aria-label`, улучшена вёрстка на узких экранах и соблюдение `prefers-reduced-motion`. Сборки по-прежнему выпускаются без подписи кода (`RELEASE_SIGNING_PUBLIC_KEY` не задан).

## 0.4.8

<!-- highlight-ru: Надёжнее база данных, расширения и сеть -->
<!-- highlight-en: Safer database recovery, extensions and networking -->

- Усилено восстановление повреждённой SQLite-базы профиля: файлы `-shm`, `-wal` и основная база переносятся с полным откатом при ошибке и защитой от смешивания со старым журналом.
- Исправлена ошибка удаления расширений в дополнительных контекстах (`ERR_FILE_NOT_FOUND`), атомарное сохранение `velocity-extensions.json`, защита ZIP-распаковщика и отложенное обновление заголовков вкладок теперь гарантированно сохраняется по таймеру и при выходе.
- Массовое удаление истории и очистка фавиконок переведены на пакетные SQL-запросы (`json_each`); перетаскивание вкладок ускорено до `O(N)`; добавлено автоматическое реагирование на смену сети Windows (`NotifyIpInterfaceChange`) и закрытие потоков HTTP/2 при ранних ошибках.
- Усилена защита прокси-мультиплексора от дублирования заголовков авторизации, обнуление секретов в памяти (`Zeroizing`), проверка путей `profiles.ini` и арифметики при импорте сессий, а также подключена проверка подписи обновлений (ожидает настройки ключа релиза).
- Все workflow переведены на Node.js 24, добавлен ручной нагрузочный workflow `perf-stress.yml` (`scripts/perf-bench.py`), обновлена доступность (`aria-label`) и подсказки отключённых кнопок во всех основных страницах интерфейса.

## 0.4.7

<!-- highlight-ru: Быстрее старт, надёжнее обновления и прокси -->
<!-- highlight-en: Faster startup, safer updates and proxy failover -->

- Окно при запуске открывается после создания верхней панели CEF: заметно ускорена отрисовка интерфейса и первая загрузка страницы без зависаний watchdog.
- Установщик обновлений теперь скачивается потоком прямо на диск с проверкой SHA-256 и ограничением источников GitHub; добавлен журнал безопасного отката дельта-обновлений и восстановление при запуске.
- Повреждённая база профиля сохраняется в резервную копию (`.corrupt-*`) вместо блокировки запуска, с уведомлением пользователя; закрытые вкладки сохраняются при приватном запуске и в нескольких окнах.
- Улучшены failover прокси и Hysteria 2/VLESS (сброс зависших сессий, zeroization секретов, защита от утечек и перегрузки), а также поддержка `$badfilter`, Widevine/разрешений CEF 158 и защита от спама внешними протоколами.
- Обновлена контрастность обоих режимов темы (WCAG AA для всех шести акцентов), убрано лишнее размытие в непрозрачном оверлее и на новой вкладке, улучшена доступность меню и группировка настроек внешнего вида.

## 0.4.6

<!-- highlight-ru: Надёжнее запуск и восстановление вкладок -->
<!-- highlight-en: More reliable startup and tab recovery -->

- Повреждённая запись сеанса или недавно закрытой вкладки больше не мешает запуску из-за ошибки кодировки. Сохраняются исправные записи и предыдущая резервная копия.
- Velocity копирует проверенный сеанс без повторной сборки JSON, сохраняет дополнительные поля и пропускает лишний запрос при неизменном списке закрытых вкладок.
- При восстановлении вкладок и списка недавно закрытых файлов браузер отличает локальные пути от сетевых ресурсов Windows и пропускает сетевые пути.

## 0.4.5

<!-- highlight-ru: Плавнее запуск и возврат вкладок после закрытия -->
<!-- highlight-en: Smoother startup and tab restore on launch -->

- По умолчанию закрытие последнего окна завершает работу Velocity. При следующем запуске возвращаются обычные вкладки. Восстановление можно отключить в разделе «Вкладки», а работу в трее включить в разделе «Внешний вид».
- При запуске окно больше не ждёт записи первой копии сеанса и обновления меню панели задач Windows. Масштаб и громкость сайтов загружаются одним запросом.
- При вводе текста и переходах между полями браузер реже просматривает страницу целиком в поисках формы входа.
- Пока активная страница загружается, браузер откладывает подготовку запасной вкладки. При запуске больше не создаются скрытые меню для всех фоновых окон.
- В чатах и лентах с изменённой громкостью вкладки браузер ищет новые плееры в добавленных элементах.
- Менеджер прокси объединяет частые обновления результатов проверок. В начале обновления подписки браузер больше не пересчитывает маршруты без изменения настроек.

## 0.4.4

<!-- highlight-ru: Надёжнее резервные прокси и проще перенос подписок VPN -->
<!-- highlight-en: Reliable proxy failover and easier VPN transfers -->

- Менеджер прокси показывает текущий сервер. На главном экране остались «Напрямую» и «Один прокси». Кнопка «Ещё» открывает системный прокси, ротацию и PAC. Если вы уже выбрали один из этих режимов, он остаётся на виду.
- Ответ от старого адреса или с прежним паролем больше не отключает обновлённый профиль. Если все серверы отказали, новый резерв подхватывается сразу. Отключённый автовозврат на основной прокси теперь сохраняется и при изменении других настроек.
- В меню «Экспортировать…» выберите файл Velocity (.vproxy), отметьте прокси и подписки, затем подтвердите запись в верхней панели. Для переноса без пароля дополнительные поля заполнять не нужно. Пароли прокси и ссылки в таком файле открыты. В списке форматов также есть защищённый файл с паролем.
- В каждой подписке можно выбрать сразу несколько стран VLESS. Поиск и счётчик помогают проверить выбор. При обновлении Velocity сохраняет только профили выбранных стран. Файл содержит полную ссылку подписки, поэтому передавайте его только доверенным людям.
- Импорт пропускает дубликаты. Включите новые прокси и нажмите «Обновить» у подписки, когда будете готовы. Подписка загружает ключи у провайдера с учётом его лимита устройств. Идентификатор исходного компьютера остаётся на нём.
- В больших списках стран появился поиск по названию и коду. Velocity распознаёт больше названий у разных провайдеров и показывает, у каких подписок отключены автоматические обновления.
- В подписках Xray и sing-box исправлен импорт заголовка Host для WebSocket и HTTPUpgrade. В YAML настройки TLS распознают и вариант `True`. В JSON и YAML распознаётся короткое имя Hysteria 2 (hy2).
- Если в подписке больше 1000 ключей, серверы за пределами прочитанной части больше не помечаются исчезнувшими. При ручном обновлении появляется предупреждение.
- При обрыве связи Velocity отклоняет неполный ответ с указанной длиной или незавершёнными блоками данных. В «Резерв и защита» можно сменить сервис проверки IP между Cloudflare, ipify и своим HTTPS-адресом.

## 0.4.3

<!-- highlight-ru: Прокси для Gemini без переключения всего браузера -->
<!-- highlight-en: Route Gemini through its own proxy -->

- Правило прокси для `gemini.google.com` теперь охватывает отдельные адреса API и ресурсов Gemini. Изменение действует и для сохранённых правил, включая автопрофили подписок. Отдельные правила для этих адресов сохраняют приоритет.
- Быстрое правило со страницы Gemini больше не распространяется на весь домен `google.com`. Прежние широкие правила можно изменить вручную.
- Если чат выдаёт ошибку при отправке, откройте правило Gemini и выберите «Добавить общие адреса Google». Перед сохранением проверьте список. Эти адреса влияют на поиск и вход в аккаунт Google во всех вкладках.

## 0.4.2

<!-- highlight-ru: Удобнее загрузки, безопаснее вкладки и заметки -->
<!-- highlight-en: Easier downloads and safer tab and note handling -->

- В меню загрузок активные и приостановленные файлы остаются в начале списка. На странице Ctrl+J можно листать записи старше первых 300. Прогресс обновляется в нужной строке без ежесекундного запроса всего списка.
- Проверка скачанного файла на медленном или отключённом диске выполняется в отдельном потоке. Если папку загрузок заменили файлом, команда открытия папки не запустит его.
- При сбое поиска в истории или загрузках можно повторить запрос. Кнопки от прежних результатов исчезают.
- Команда «Закрыть дубликаты» различает вкладки с разными прокси и отдельные разделы веб-приложений, например `#/inbox` и `#/sent`. Она пропускает вкладки со звуком, загрузкой страницы или обнаруженным черновиком.
- Заметка на новой вкладке сохраняется при сбросе настроек. При одновременной правке в разных окнах можно сравнить обе версии и выбрать нужную. Подтверждение сохранения появляется после записи на диск.
- Изменения виджетов видны в других окнах. Изменение посторонних настроек больше не заставляет каждую открытую страницу заново получать параметры загрузки файлов.
- Если включена очистка истории при выходе, после сбоя старый список закрытых вкладок больше не возвращается при следующем обычном запуске. При очистке списка загрузок удаляются и записи о передачах, прерванных выходом из браузера. Файлы остаются на диске.

## 0.4.1

<!-- highlight-ru: Безопасная очистка истории и списка загрузок -->
<!-- highlight-en: Safer history and download cleanup across windows -->

- На странице «Приватность → Данные» в приватном окне больше нельзя случайно стереть обычную историю. Очистка списка загрузок затрагивает только выбранный режим. Скачанные файлы остаются на диске.
- Если при совместной очистке истории и списка загрузок произошла ошибка записи, обе операции отменяются. Браузер сообщает об ошибке и даёт повторить очистку.
- После полной очистки открытые страницы истории сразу убирают старые записи. Запоздалые ответы поиска и сохранения сессии больше не возвращают старый список посещений или закрытых вкладок.
- Если во втором окне уже удалили выбранное посещение, браузер обновит список и предложит выбрать записи заново. Новая страница с тем же номером записи останется в истории.

## 0.4.0

<!-- highlight-ru: Один поиск по вкладкам, закладкам и истории -->
<!-- highlight-en: Search tabs, bookmarks and history together -->

- Нажмите Ctrl+Shift+A, чтобы найти страницу среди открытых и недавно закрытых вкладок, закладок и истории. Можно выбрать один раздел или искать сразу везде. Повторные посещения одного сайта больше не вытесняют остальные совпадения. В приватном окне поиск ограничен его вкладками.
- Ctrl+F находит фразы, даже если часть текста выделена жирным или оформлена ссылкой. На динамических страницах повторный поиск учитывает новый текст. Устаревший счётчик совпадений исчезает при вводе следующего запроса.
- В истории можно выбрать диапазон посещений двумя щелчками по флажкам с Shift на втором щелчке. При подгрузке старых записей уже показанные строки остаются на месте.
- Редакторы чатов с ролью текстового поля и редакторы простого текста сохраняют защиту от автоматической выгрузки вкладки после потери фокуса.
- При временной ошибке записи браузер повторно сохраняет актуальную сессию. При переключении вкладок он больше не переписывает неизменившийся список недавно закрытых страниц.
- Распознавание адресов и цен в выделенном тексте перенесено на Rust. Почтовые адреса больше не предлагаются как ссылки на сайты, а в адресах статей сохраняются парные скобки.
- Предпросмотр по Shift работает и над значками внутри веб-компонентов. Если при наведении сайт заменил ссылку, браузер не откроет другую страницу. Escape отменяет появление панели выделения.

## 0.3.50

<!-- highlight-ru: Надёжнее установка расширений и работа их кнопок -->
<!-- highlight-en: Safer extension installs and more reliable toolbar actions -->

- При установке расширения сразу после запуска очистка старых версий больше не удаляет файлы, которые браузер ещё не успел зарегистрировать. Очистка проходит один раз в фоне и не задерживает открытие первого окна.
- Повторное нажатие на кнопку расширения во время ожидания больше не отправляет вторую команду. Если действие недоступно, открывается меню расширения. Если вы уже перешли на другую вкладку, запоздалое меню не появится.
- После сбоя служебной страницы расширения Velocity может открыть её заново. Неудачный запуск одного расширения больше не мешает остальным.
- Панель получает список закреплённых расширений только при изменениях. Браузер загружает недавние значки сайтов из кеша, не сортируя все изображения вместе с адресами.

## 0.3.49

<!-- highlight-ru: Безопасная выгрузка фоновых вкладок -->
<!-- highlight-en: Safer background tab unloading -->

- В Windows браузер ждёт подтверждения от Chromium перед выгрузкой приостановленной вкладки. Если в этот момент начался звонок с доступом к микрофону или камере, заиграл звук или началась загрузка файла, вкладка продолжает работать в фоне.
- Проверка несохранённых данных теперь замечает изменения флажков, переключателей и выпадающих списков, а также удаление текста из заполненного поля.
- После простоя Velocity распределяет работу с фоновыми вкладками между несколькими проходами. При нехватке памяти обычный таймер уступает место проверке памяти.
- На странице «Производительность» браузер передаёт сведения о запуске и недавних загрузках страниц только при изменениях. Очистка истории убирает записи при следующем обновлении.

## 0.3.48

<!-- highlight-ru: Восстановление вкладок и большие папки закладок -->
<!-- highlight-en: Tab recovery and large bookmark folders -->

- Если при восстановлении сессии Windows не удалось создать одно из окон, его вкладки сохраняются в доступном обычном окне. Фоновые страницы ждут выбора вкладки.
- При запуске Velocity меньше копирует данные сессии. Восстановленные вкладки получают сохранённые значки, даже если локальный кеш загрузился позже. Свежий значок открытой страницы остаётся на месте.
- Большие папки на панели закладок открываются частями. Нажмите «Ещё закладки», чтобы продолжить список. При изменении ширины окна меню начинается с первой закладки, которой не хватило места.
- Поиск по закладкам готовит результаты в фоновом потоке Rust. При смене значка обновляются строки нужного сайта. Одинаковые картинки в списке результатов и на панели вкладок передаются в интерфейс один раз за обновление.

## 0.3.47

<!-- highlight-ru: Меньше фоновых запросов при запуске -->
<!-- highlight-en: Fewer background requests at startup -->

- При быстром переходе или перезагрузке в Windows запоздалый сетевой ответ больше не меняет HTTP-статус и адрес нового запроса. Для пустого ответа проверяется, к какой загрузке он относится. Если сайт прислал страницу с объяснением ошибки или проверкой, Velocity сохраняет её.
- При запуске, импорте и просмотре закладок и ярлыков браузер по умолчанию использует сохранённые значки. Для автоматического получения недостающих значков включите «Настройки → Конфиденциальность → Загружать значки сайтов в фоне». В приватных окнах эта опция не действует.
- Повторные уведомления Chromium об одном и том же списке значков больше не начинают загрузку заново. Если страница сменилась или вкладка закрыта, запоздалый результат отбрасывается. Изменения значка, например при новом сообщении, по-прежнему учитываются.
- Значок, полученный в фоне, больше не заменяет свежий значок открытой страницы. Одинаковые данные не записываются повторно в базу.

## 0.3.46

<!-- highlight-ru: Отдельная тема для сайтов в Windows -->
<!-- highlight-en: Independent website appearance on Windows -->

- Тёмная панель Velocity больше не навязывает сайтам тёмную тему. По умолчанию страницы получают системное предпочтение Chromium. В разделе «Настройки → Внешний вид → Оформление сайтов» можно выбрать светлое оформление, тёмное или «Как в Velocity». Если при тёмной теме видны серые поля вокруг белого содержимого, выберите «Светлое» и обновите вкладку. Собственная тема сайта или расширения может иметь приоритет.
- При отказе в доступе или ограничении частоты запросов Velocity останавливает цепочку загрузки значков. Резервный загрузчик больше не скачивает повторно отсутствующие файлы. Сайты по-прежнему могут попросить пройти проверку.
- Фильтр запросов использует результат сравнения доменов сразу для списка блокировки, правил и исключений. Сократили работу при обработке длинных списков значков.

## 0.3.45

<!-- highlight-ru: Стабильнее выбор сервера для сайтов и вкладок -->
<!-- highlight-en: More stable server selection for sites and tabs -->

- В Windows светлые страницы с прозрачным фоном больше не получают графитовые поля от тёмной темы браузера. Цвета, заданные самим сайтом, сохраняются.
- В проверку совместимости Windows добавлена тестовая страница с прозрачными полями, белой карточкой и тёмной панелью.
- «Показать в папке» в панели и списке загрузок Windows передаёт Проводнику сам файл для выделения. Исправлено открытие «Документов» вместо папки загрузки для путей с пробелами.
- При автоматическом выборе страны или группы серверов для сайта очередной замер задержки сохраняет проверенный рабочий сервер. При отказе Velocity по-прежнему пробует резерв. Ручная смена сервера и ротация доступны как раньше.
- При смене маршрута на том же сайте панель сообщает, что IP-адрес мог измениться. Если вкладка перешла в другое хранилище cookie, подсказка объясняет, почему сайт может попросить снова войти.
- Добавлены проверки сохранения cookie при обновлении и перезапуске, восстановления вкладок с отдельным прокси и совместимости встроенного фильтра с ресурсами Turnstile, reCAPTCHA и hCaptcha.

Сайты могут по-прежнему запрашивать проверку. Даже один и тот же сервер провайдера может использовать разные выходные IP-адреса.

## 0.3.44

<!-- highlight-ru: Меньше работы при обновлении панели вкладок -->
<!-- highlight-en: Less work when refreshing the tab strip -->

- При изменении звука, загрузки или состояния вкладки ядро передаёт панели только изменяемые признаки. Заголовок и адрес остаются на месте, даже если одновременно поменялся порядок вкладок.
- При полном обновлении панели браузер повторно использует подписи и состояние кнопок. Это особенно заметно в замерах на больших списках вкладок.
- Если сохранённая позиция не совпадает с идентификатором вкладки, панель запрашивает актуальный список.

При обновлении с 0.3.42 и более ранних версий учитывайте переход базы профиля на схему 19. Для отката нужна копия данных, сделанная до перехода при закрытом браузере.

## 0.3.43

<!-- highlight-ru: Автовыбор сервера для сайта и восстановление вкладок -->
<!-- highlight-en: Automatic server selection per site and tab recovery -->

- В правилах сайтов можно выбрать автоматический профиль подписки. Если сервер не отвечает, Velocity пробует другой из той же группы. Если группа пропала, правило блокирует подключение до выбора доступного профиля.
- При объединении длинных списков сайтов у каждой части остаётся свой номер, даже если названия шаблонов не помещаются целиком.
- Открытые и недавно закрытые вкладки сохраняются вместе. Если запись прервалась, при восстановлении используется предыдущий целый снимок.
- При перетаскивании вкладки отмена больше не меняет порядок. Обновление заголовка или значка одной вкладки не требует заново обходить все кнопки панели.
- Окна настроек делят одну проверку обновлений. Запоздалый ответ больше не заменяет свежий результат проверки.

**Перед обновлением.** При первом запуске база профиля обновится до схемы 19. Если понадобится вернуться на 0.3.42, заранее закройте Velocity и сохраните копию каталога данных. Для обычной установки это `%LOCALAPPDATA%\Velocity Browser`. Старая версия не открывает обновлённую базу.

## 0.3.42

<!-- highlight-ru: Надёжнее резервные копии закладок и управление с клавиатуры -->
<!-- highlight-en: More reliable bookmark backups and keyboard controls -->

- HTML-экспорт сохраняет закладки даже в глубоко вложенных папках. Удаление папки всегда требует подтверждения: другое окно могло наполнить папку после открытия списка.
- Восстановление больших наборов вкладок не перепроверяет весь список закреплённых при каждом добавлении. Список закрытых вкладок сохраняется напрямую, в прежнем порядке.
- Escape отменяет отложенный поиск по странице. Enter и Shift+Enter больше не запускают одну и ту же операцию дважды. Кнопки внутри адресной строки с клавиатуры открывают только своё меню.
- При выборе цвета и отмене редактирования профиля фокус остаётся там, где ожидается. Поздний ответ об открытии загрузки не закрывает новое меню.
- Запрос установки из магазина ждёт, пока пользователь закончит проверку разрешений предыдущего расширения.
- Страница производительности получает из Rust только 15 отображаемых замеров, сохраняя полную историю замеров внутри браузера.

- При обновлении подписки Velocity сохраняет объявленные поставщиком автопрофили, в том числе отдельные группы для ИИ и EU. При отказе выбирается другой сервер только из выбранной группы; без доступных серверов прямого подключения нет. Ручной выбор остаётся доступен.
- В правилах сайтов можно отметить несколько строк и удалить их одним действием или подтвердить удаление всего видимого набора. Прокси и подписки не удаляются.
- Появились флаги Казахстана, Республики Корея, Сингапура, США и Турции. Из контекстного меню страницы можно перевести выделенный текст через прокси исходной вкладки, если он задан; для длинного фрагмента браузер сообщает об усечении.
- Когда правило меняет маршрут с прямого на прокси, старое прямое соединение закрывается сразу. Подсказка объясняет, как назначить прокси всей вкладке, а не только одному домену.

## 0.3.41

<!-- highlight-ru: Восстановление вкладок и меньше работы в фоне -->
<!-- highlight-en: Improved tab restore and less background work -->

- Ручное и автоматическое восстановление вкладок используют общую логику. Сохраняются закрепление, масштаб и прокси, а фоновые вкладки загружаются при открытии.
- Браузер запрашивает состояние фоновой вкладки только тогда, когда та подходит для усыпления или выгрузки.
- Старые ответы поиска не подменяют результаты в истории. Поиск по загрузкам обрабатывает подробности только для строк, которые покажет.
- При длинном списке подсказок адресная строка сортирует только нужные результаты, сохраняя их прежний порядок.
- Официальные сборки выходят для Windows x64. Linux x86_64 остаётся экспериментальным и не входит в релиз.

## 0.3.40

<!-- highlight-ru: Поиск шаблонов и сохранение правил одним действием -->
<!-- highlight-en: Search site templates and save rules in one operation -->

- В окне «Добавить правило» можно найти шаблон по названию сервиса или домену. В длинном списке прокси работает поиск по имени и адресу.
- Несколько шаблонов сохраняются вместе. Если одно правило не удалось добавить, остальные правила из этого набора тоже не записываются. Уже сохранённые правила остаются на месте.
- Выпадающие списки в настройках и при замене прокси учитывают тему браузера. Escape закрывает раскрытый список перед окном.
- Быстрое меню VPN выбирает лучший сервер без полной сортировки группы. При подключении по стране обрабатывается только выбранная подписка. Одинаковые названия стран из разных подписок различает ядро Rust.

## 0.3.39

<!-- highlight-ru: Выбор страны и автоматическое переключение VPN -->
<!-- highlight-en: Country selection and automatic VPN failover -->

- В меню прокси и диспетчере появилась одна строка на страну для каждой подписки. Рядом видны задержка и отметка выбора.
- Нажмите на страну. Velocity проверит подключения и выберет доступное с наименьшей измеренной задержкой. При отказе переключится на другой сервер той же страны и подписки.
- Кнопка «Выбрать сервер вручную» возвращает полный список. Правила сайтов и подключения отдельных вкладок сохраняются.
- Поддерживаются флаги, в том числе в URL-кодировке, распространённые названия и коды стран. Расширенный импорт учитывает группы Xray и дополнительные форматы ответов провайдеров.
- В правилах сайтов списки шаблонов и прокси используют тему браузера и поддерживают навигацию с клавиатуры. Рекомендуемый прокси выбирается в Rust.
- При нехватке памяти обработчик фоновых вкладок хранит только восемь кандидатов, сохраняя прежний порядок при равных условиях.

## 0.3.38

<!-- highlight-ru: Больше подключений из подписки OpenGate -->
<!-- highlight-en: More connections from OpenGate subscriptions -->

- Для подписок OpenGate с включённой отправкой идентификатора устройства браузер запрашивает также список Xray. Новые маршруты из него добавляются без повторов. В карточке существующей подписки нажмите «Обновить».
- После ошибки при загрузке VPN-ключей можно повторить запрос в том же окне. Вводить ссылку заново не нужно.
- Если провайдер не принял идентификатор устройства и одновременно прислал устаревший сигнал лимита, Velocity теперь показывает причину отказа точнее. Явное сообщение о достижении лимита по-прежнему останавливает загрузку.
- Во время загрузки нельзя случайно изменить отправку идентификатора. Для автообновления сохраняется тот же выбор, с которым получены ключи.

## 0.3.37

<!-- highlight-ru: Выбор прокси для правил сайтов -->
<!-- highlight-en: Better proxy choices for site rules -->

- При удалении прокси и настройке правил браузер сначала предлагает работающие подключения с меньшей задержкой. Ключ, исчезнувший из подписки, остаётся доступен вручную, но больше не рекомендуется.
- Если подходящей замены нет, новое правило предлагает выбрать прокси вручную. Существующие привязки сохраняются.
- При смене типа прокси редактор сохраняет порт из профиля или вставленного адреса, даже если этот номер совпадает со стандартным портом другого протокола.
- Редактор и сохранённый профиль используют одни и те же подсказки о шифровании и проверке сертификата.

## 0.3.36

<!-- highlight-ru: Предпросмотр ссылок и проверка прокси -->
<!-- highlight-en: Link previews and more reliable proxy checks -->

- «Предпросмотр ссылки» в контекстном меню открывает страницу поверх текущей вкладки. Закрытие меню больше не закрывает сам предпросмотр.
- Если сервис проверки IP ограничил запросы, работающий прокси больше не попадает из-за этого в список недоступных. Быстрые ответы учитываются в счётчике «Проверить все прокси».
- При удалении подписки с ключами браузер ждёт подтверждения удаления и учитывает выбранную замену для правил сайтов.
- Разные профили на одном адресе и порту теперь сохраняются отдельно. Подписки не перезаписывают ключи друг друга. Для уже добавленной подписки нажмите «Обновить».
- Поддерживаются списки конфигураций Xray в поле `configs`, последовательные документы JSON и новое имя поля открытого ключа REALITY. Автоматическое обновление разбирает список в фоновом потоке.
- Если ключ изменился, результат проверки старого подключения больше не отключит новое. Поздний ответ от удалённой подписки не добавит её ключи снова.

## 0.3.35

<!-- highlight-ru: Закладки по папкам и компактное меню прокси -->
<!-- highlight-en: Folder-by-folder bookmarks and a leaner proxy menu -->

- Диспетчер закладок загружает ссылки только из открытой папки. Из «Других закладок» снова можно вернуться на панель по цепочке папок.
- Если открыть редактор во время перехода между папками, новая закладка по умолчанию сохраняется в папке, видимой при нажатии. Отмена больше не перезагружает список.
- Меню прокси запрашивает только данные для переключения маршрута. При частых изменениях список в диспетчере больше не застревает на устаревшем состоянии.
- Ядро группирует ключи подписок и считает среднюю задержку по успешным проверкам с известным временем ответа.
- Страница производительности получает из ядра готовую сводку памяти. В диагностике с 20 вкладками теперь видно, сколько памяти занимали процессы каждого типа.

## 0.3.34

<!-- highlight-ru: Быстрое меню вкладок и точный счётчик дубликатов -->
<!-- highlight-en: Leaner tab menus and accurate duplicate counts -->

- Если вкладка уже закрыта, запоздалая команда «Закрыть другие вкладки» больше не затронет оставшиеся страницы.
- Счётчик дубликатов учитывает закреплённые вкладки и активную страницу. Он показывает, сколько вкладок действительно закроет команда.
- Меню вкладки открывается без дополнительных запросов за полным списком вкладок и настройками прокси.
- Поиск по вкладкам (Ctrl+Shift+A) получает только нужные для списка данные. При большом числе вкладок со значками это заметно уменьшает объём передачи.

## 0.3.33

<!-- highlight-ru: Бережная выгрузка фоновых вкладок -->
<!-- highlight-en: Safer unloading of background tabs -->

- Время до сна вкладки теперь отсчитывается с момента переключения на другую вкладку. Даже после долгой работы со страницей она не засыпает сразу после переключения.
- При ручной выгрузке браузер проверяет, нет ли на странице черновика. Вкладки с активными загрузками, захватом камеры или микрофона и воспроизведением звука остаются открытыми.
- Страница «Производительность» получает список вкладок и счётчики за один запрос. Значки и список недавно закрытых страниц больше не пересылаются при каждом обновлении.
- Часы на новой вкладке приостанавливаются, когда их не видно. При возвращении время сразу обновляется.

## 0.3.32

<!-- highlight-ru: Меньше повторных обновлений вкладок -->
<!-- highlight-en: Fewer redundant tab strip updates -->

- Когда меняется счётчик блокировок или ход загрузки файла, браузер больше не пересылает заново заголовки и адреса всех вкладок. Панель пропускает повторную отрисовку неизменившегося списка.
- При закрытии и перемещении вкладок ядро передаёт их новый порядок отдельно от изменившихся данных.
- После перезагрузки панели или пропуска обновления браузер восстанавливает полный список вкладок, закладки и значки. Запоздалые ответы не возвращают прежний порядок.

## 0.3.31

<!-- highlight-ru: Поиск и восстановление закрытых вкладок -->
<!-- highlight-en: Tab search and reopening closed tabs -->

- В поиске по вкладкам (Ctrl+Shift+A) после нажатия Delete теперь открывается именно та закрытая вкладка, которую вы выбрали. Раньше сдвиг списка мог привести на другую страницу.
- При переносе вкладки в другое окно она больше не попадает в заполненный список недавно закрытых и не вытесняет из него старую запись.
- Ядро на Rust сортирует совпадения из истории и исключает повторы до отправки результатов в окно поиска. Интерфейс получает до десяти записей со значками. На самой странице истории по-прежнему доступны все посещения.

## 0.3.30

<!-- highlight-ru: Точнее выбор подсказок в адресной строке -->
<!-- highlight-en: More reliable address bar suggestions -->

- Если после выбора подсказки изменить текст и сразу нажать Enter, браузер откроет новый запрос. Раньше он мог перейти по старому адресу.
- При быстром наборе адресная строка ждёт текущего ответа и запрашивает подсказки только для последнего варианта текста.
- Ядро на Rust готовит поисковый запрос один раз для всех вкладок. На новую вкладку передаются только семь отображаемых подсказок и их значки.

## 0.3.29

<!-- highlight-ru: Быстрое удаление выбранных записей истории -->
<!-- highlight-en: Faster deletion of selected history entries -->

- Выбранные посещения теперь удаляются одной командой. Ядро на Rust пересчитывает статистику каждой затронутой страницы один раз.
- Если при удалении произошла ошибка, вся операция отменяется. Выделение сохраняется, чтобы можно было повторить попытку.

## 0.3.28

<!-- highlight-ru: Меньше фоновой работы и обновлений панели вкладок -->
<!-- highlight-en: Less background work and fewer tab strip updates -->

- При обновлении панели Rust передаёт состояние вкладок без промежуточных копий дерева данных. Интерфейс пропускает повторную запись атрибутов вкладок.
- Если у сайта нет значка, буква на вкладке теперь меняется вместе с заголовком страницы.
- Скрытая страница загрузок перестаёт запрашивать список файлов. Сами загрузки продолжаются.
- Страница производительности и системный виджет ждут ответа даже при высокой нагрузке. В скрытой вкладке таймеры опроса останавливаются, при возврате данные обновляются.

## 0.3.27

<!-- highlight-ru: Громкость после перезапуска и настройки расширений -->
<!-- highlight-en: Restored tab volume and more reliable extension settings -->

- При восстановлении сеанса активная и фоновые вкладки используют сохранённую громкость сайта, в том числе 0%. При ручном восстановлении фоновые вкладки также учитывают масштаб сайта.
- На странице расширений запоздалый ответ больше не возвращает устаревшее предложение перезапустить браузер. При обновлении списка сохраняются введённые адреса сайтов и выделение текста.
- Двойной щелчок по кнопке «Повторить» на странице загрузок и в меню больше не отправляет две команды подряд.

## 0.3.26

<!-- highlight-ru: Заметки и ярлыки на новой вкладке -->
<!-- highlight-en: More reliable notes and shortcuts on the new tab page -->

- При выходе из поля заметки или переключении вкладок браузер сразу отправляет последние правки на сохранение. Добавлен счётчик символов.
- Обновление виджетов из другого окна больше не подменяет черновик старым текстом и не сбрасывает курсор.
- Запоздалые ответы больше не возвращают старые ярлыки. При обновлении списка сохраняется фокус клавиатуры.
- В узком окне длинное название поисковой системы сокращается, оставляя место для запроса.

## 0.3.25

<!-- highlight-ru: Исправлен вылет при удалении расширений -->
<!-- highlight-en: Fixed a crash when removing extensions -->

- Исправлен вылет при повторной загрузке служебной страницы удаления. Запоздалые события и повторные попытки от предыдущего расширения больше не должны мешать удалению следующего.
- В проверку совместимости на Windows x64 добавлены SponsorBlock и Return YouTube Dislike.

## 0.3.24

<!-- highlight-ru: Новая вкладка, звук и импорт нескольких серверов Xray -->
<!-- highlight-en: New tab design, audio fixes and multi-server Xray import -->

- Обновлены часы, фон, ярлыки и виджеты новой вкладки. Добавлена кнопка перехода. При быстром вводе Enter больше не открывает подсказку от предыдущего запроса.
- Усиление звука ждёт выбора источника у пустого плеера. После возвращения громкости к 100% приостановленный аудиоконтекст снова запускается при взаимодействии со страницей.
- Для Xray поддержан импорт нескольких серверов VLESS и Hysteria 2 и нескольких пользователей VLESS. Можно вставить отдельный JSON-объект исходящего подключения.
- Расширен набор проверок сайтов и расширений в сборке Windows x64.

## 0.3.23

<!-- highlight-ru: Защита от случайной очистки истории и загрузок -->
<!-- highlight-en: Safer history and download list cleanup -->

- Перед удалением всех посещений одной страницы браузер показывает её адрес и просит подтверждение. Отдельное посещение по-прежнему можно убрать сразу.
- Перед очисткой списка загрузок браузер поясняет, что файлы останутся на диске, а текущие и приостановленные загрузки сохранятся.
- Запоздалые ответы поиска больше не возвращают удалённые посещения на экран. После успешной очистки старые записи исчезают даже при сбое повторной загрузки списка.
- Пока форма сохраняется, Escape и клик за её пределами не закрывают окно. При ошибке введённые данные остаются доступными для исправления.

## 0.3.22

<!-- highlight-ru: Плавная перестановка вкладок и проценты загрузки -->
<!-- highlight-en: Smoother tab reordering and download percentages -->

- При быстрой перестановке вкладок завершение старой анимации больше не прерывает новую.
- Запоздалый ответ поиска не заменяет открытую папку закладок. Иконки сайтов обновляются без перестройки списка и потери фокуса.
- В закладках и загрузках можно сбросить поиск из пустого списка. Кнопка «Очистить всё» скрывается при фильтрации загрузок, чтобы случайно не убрать остальные записи.
- Для загрузок известного размера показан процент выполнения. Экранный диктор получает значение прогресса. При паузе индикатор останавливается.

## 0.3.21

<!-- highlight-ru: Плавное закрытие вкладок и исправленные подсказки поиска -->
<!-- highlight-en: Smoother tab closing and unobstructed search suggestions -->

- При закрытии вкладка исчезает на своём месте. Соседние вкладки плавно меняют положение и ширину, кнопка «+» перемещается вместе с ними.
- Если закрыть несколько вкладок подряд, каждое следующее движение начинается с текущей позиции. Настройка уменьшения движения по-прежнему учитывается.
- На новой вкладке список поисковых подсказок отображается поверх плиток сайтов, в том числе при наведении мыши.
- Перезапуск дольше ждёт освобождения профиля и сохраняет текущее окно при ошибке запуска нового процесса. Для расширений с недоступными файлами вместо повторного перезапуска предлагается переустановка с подтверждением.
- Включены изменения из 0.3.20, в том числе обновлённые иконки сайтов на вкладках, плитках и в закладках.

## 0.3.20

<!-- highlight-ru: Иконки вкладок и закладок (SVG) и полный шаблон Gemini -->
<!-- highlight-en: SVG favicons on tabs & bookmarks, expanded Gemini preset -->

- Исправлены отсутствующие фавиконки на вкладках: добавлена поддержка SVG-иконок (включая Gemini, DeepSeek, GitHub) и встроенных `data:image/svg+xml` со строгой проверкой безопасности, приоритет растровых иконок перед SVG, повышен лимит размера (128 КБ) и числа кандидатов, а также добавлен автоматический запрос `/favicon.ico` на сайтах, которые не объявляют `<link rel="icon">`.
- Исправлены фавиконки в закладках и на плитках новой вкладки: страница «Закладки» теперь отображает иконки сайтов вместо стандартного значка, поиск по кэшу сопоставляет домены с `www.` и без него, панель закладок и папки подтягивают сохранённые иконки из SQLite, недостающие иконки докачиваются в фоне через прокси-контекст браузера, а открытые вкладки «Новая вкладка» и «Закладки» обновляют иконки сразу после загрузки.
- Расширен шаблон маршрутизации «Gemini» в менеджере прокси: добавлены недостающие RPC- и веб-домены Google AI (`robinfrontend-pa.googleapis.com`, `geller-pa.googleapis.com`, `waa-pa.clients6.google.com`, `jnn-pa.googleapis.com`, `alkali-pa.clients6.google.com`, `signaler-pa.clients6.google.com`, `ogads-pa.clients6.google.com`, `peoplestack-pa.clients6.google.com`, `gemini.google`, `labs.google`, `notebooklm.google.com` и др.), устраняющие ошибку региона `(1060)`.

## 0.3.19

<!-- highlight-ru: Поиск по вкладкам сохраняет прокрутку и показывает домены -->
<!-- highlight-en: Tab search keeps your scroll position and shows domains -->

- В поиске по вкладкам (Ctrl+Shift+A) видны домены сайтов, выбранная строка выделена цветной полосой, а высота строк сохраняется даже при сотнях вкладок.
- При вводе текста браузер повторно использует строки и подготовленные для поиска названия и адреса. Окно не запрашивает изменение размера, если его габариты остались прежними.
- Поздний ответ истории дополняет список без сброса прокрутки. Удержание Delete в поиске больше не закрывает несколько вкладок подряд.

## 0.3.18

<!-- highlight-ru: Удобнее искать и удалять записи в истории -->
<!-- highlight-en: Easier search and selection in browsing history -->

- Если поиск по истории ничего не нашёл, кнопка «Сбросить поиск» возвращает список посещений и фокус в поле поиска.
- При смене результатов поиска прежние отметки снимаются. Ускорена работа с большим количеством выбранных записей.
- После удаления всей загруженной страницы автоматически появляются более ранние посещения, если они есть.
- Экранные дикторы теперь озвучивают название и время посещения для каждого флажка.

## 0.3.17

<!-- highlight-ru: Защита звука DRM, PiP в Shadow DOM и Hysteria2 IPv4/IPv6 -->
<!-- highlight-en: DRM audio protection, Shadow DOM PiP and Hysteria2 failover -->

- Исправлено пропадание звука на DRM-видео (Иви, Кинопоиск, Okko, Netflix) при усилении громкости вкладки выше 100%: элементы с `mediaKeys` больше не перехватываются через Web Audio API; регулировка громкости и режим «Картинка в картинке» (PiP) теперь также находят плееры внутри Shadow DOM и same-origin `iframe`.
- В клиенте Hysteria2 реализован перебор и параллельная гонка (Happy Eyeballs) всех разрешённых IPv4/IPv6 адресов сервера с гарантированным закрытием невыбранных UDP-сокетов, что повышает надёжность подключения на dual-stack и multi-IP серверах.
- Добавлена заглушка `adsbygoogle.js` для совместимости с сайтами, проверяющими `window.adsbygoogle.loaded`; чтение кэшированных списков фильтров ограничено потоково без дублирования буфера в памяти, а внедрение косметических стилей надёжно повторяется при раннем `readystatechange`.
- Индикатор звука вкладки теперь корректно сбрасывается при аварийном завершении процесса рендерера CEF, чтобы вкладка не оставалась заблокированной от засыпания.
- Повышена надёжность восстановления сессий и навигации: ротация `current → previous` при запуске выполняется в атомарном savepoint, опасные схемы (`javascript:`, `data:`) отсеиваются при восстановлении, предпросмотр ссылок (Link Peek) работает внутри Shadow DOM, а адресная строка проверяет диапазон портов `1..=65535` для IPv6-литералов.

## 0.3.16

<!-- highlight-ru: Ускорение фильтра, истории, YouTube/Rutube и расширений -->
<!-- highlight-en: Faster ad filter & history, YouTube/Rutube & popup fixes -->

- Ускорена фильтрация сетевых запросов в IO-потоке CEF: исключения `$document` индексируются по токенам, сканирование длинных `data:` URL ограничено, главные навигации и несетевые схемы (`data:`, `blob:`, `chrome-extension:`) пропускаются сразу, а разбор хоста обходится без лишних аллокаций `Url::parse` на каждом подресурсе.
- Ускорена работа с историей в SQLite: запись визита (`record_visit`) выполняется в одном атомарном savepoint (вдвое меньше WAL-коммитов на каждый переход), а удаление отдельных визитов и диапазонов больше не сканирует всю таблицу `history_urls`.
- Исправлено поведение на видеоплатформах: на YouTube при скрытии anti-adblock окна больше не остаётся блокирующая клики подложка (`tp-yt-iron-overlay-backdrop`) и блокировка прокрутки; на Rutube убран лишний обход больших JSON и принудительный reflow (`offsetParent`) на страницах без плеера.
- Улучшена совместимость расширений: встроенные `iframe` (`about:blank`, `about:srcdoc`, веб-виджеты) внутри всплывающего окна расширения больше не перехватываются в новую вкладку, фокус внутри фрейма не закрывает окно расширения, а per-tab бейджи учитывают `pendingUrl` во время загрузки вкладки.
- Улучшен перевод страниц: восстановлена разбивка коротких подписей при склейке маркера разделителя Google Translate, экранируются случайные управляющие символы, а `MutationObserver` теперь отслеживает динамические изменения внутри Shadow DOM.

## 0.3.15

<!-- highlight-ru: Ускорение закладок и прокси, SPA-вкладки расширений -->
<!-- highlight-en: Faster bookmarks, leaner proxy tunnels, SPA extension tabs -->

- Ускорена работа с большими папками закладок в SQLite: операции добавления, массового импорта и удаления теперь выполняются в атомарных savepoint-транзакциях, а перенумерация пропускает неизменившиеся позиции (при удалении с конца папки вместо пересчёта тысяч строк обновляется 0 соседних).
- Снижено потребление памяти на открытых HTTPS/WebSocket-туннелях прокси: буферы заголовков и остатков рукопожатия освобождаются сразу перед передачей трафика в `proxy/front.rs` и `proxy/gateway.rs`, а проверка секрета front door переведена на сравнение за постоянное время.
- Улучшена совместимость всплывающих окон расширений (`chrome.tabs.query`): активная вкладка теперь находится и во время загрузки (`pendingUrl`), и на SPA-сайтах с `#`-фрагментами (Telegram Web, Иви, VK, Gmail).
- Поиск на странице (`Ctrl+F`) в CEF теперь ищет внутри Shadow DOM, автоматически обновляется при перерисовке SPA и безопасно ограничивает границы диапазонов для Unicode-символов с изменением длины регистра.
- Усилена защита HTTP Range и дельта-обновления от переполнений и некорректных смещений в повреждённых ZIP-архивах.

## 0.3.14

<!-- highlight-ru: Индикатор звука вкладок, видео-заглушки и Shadow DOM -->
<!-- highlight-en: Tab audio indicator, video ad stubs and Shadow DOM autofill -->

- Реализовано пассивное определение воспроизведения звука и видео во вкладках CEF (включая встроенные фреймы плееров): теперь на вкладке появляется значок динамика, а менеджер жизненного цикла вкладок не усыпляет и не выгружает фоновые вкладки с музыкой и видео.
- Добавлены скрипты-заглушки для Yandex Video Ad SDK (`adsdk.js`, `video-ad-sdk.js`) и VK/myTarget RBAdman (`rbadman-html5`), чтобы плееры Кинопоиска, Иви, Okko, Rutube и VK Видео мгновенно переходили к контенту без подвисания на рекламе; на Rutube проверка рекламного оверлея ограничена контейнером плеера.
- Менеджер паролей теперь распознаёт, сохраняет и автозаполняет формы входа внутри Shadow DOM (с `composed: true` для React/Vue/Web Components) и запоминает логин на двухшаговых формах входа (`type=email`, поля `login/phone`).
- Улучшена совместимость расширений и фильтрации: парсер `manifest.json` принимает висячие запятые и нормализует локали (`pt-BR` → `pt_BR`), принимаются локализованные ссылки Edge Add-ons (`/ru-ru/addons/detail/...`), списки фильтров корректно читают UTF-8 BOM, а исключения щита сайта действуют и для sandboxed iframe.
- В VLESS добавлен таймаут для рукопожатий транспортов (`WebSocket`, `HTTPUpgrade`, `gRPC`, `XHTTP`) и отклонение переводов строки (CRLF) в параметрах WebSocket.

## 0.3.13

<!-- highlight-ru: Поддержка OAuth/3DS окон (window.opener) и фоновых кликов -->
<!-- highlight-en: Native OAuth/3DS popups (window.opener) and middle-click -->

- Добавлено нативное подключение пользовательских `window.open()` всплывающих окон как вкладок CEF с сохранением живой связи `window.opener` и `postMessage` — это обеспечивает работу входа через OAuth (Google, VK ID, Яндекс, Сбер) и подтверждений банковских платежей 3DS с автоматическим возвратом фокуса после `window.close()`.
- Средняя кнопка мыши и `Ctrl+клик` по ссылкам теперь открывают вкладку в фоне, а `Shift+клик` — в новом окне (реализованы `on_open_urlfrom_tab` и обработка `WindowOpenDisposition`).
- Расширен автопоиск Widevine CDM (добавлены Opera, Opera GX, Chrome Beta и Edge Beta) и обновлена документация после подтверждения `Widevine MP4/WebM: player attached` в самотесте Windows.
- Добавлены скрипты-заглушки для Top.Mail.Ru / VK Pixel (`_tmr`), Facebook Pixel (`fbq`), Yandex Header Bidding (`Ya.headerBidding`), `tag_turbo.js` и `ima3_debug.js`.

## 0.3.12

<!-- highlight-ru: Улучшенная совместимость фильтров, перевода и Hysteria2 -->
<!-- highlight-en: Better adblock compatibility, translation and Hysteria2 -->

- Улучшена совместимость блокировщика рекламы с подписками AdGuard Russian, RuAdList и uBlock Filters: исключения `$all` и `$document,...` теперь корректно разрешают подресурсы, поддержаны домены с маской TLD (`yandex.*`, `ivi.*`, `google.*`) в сетевых и косметических правилах, а regex-правила с опциями и HTML/процедурные правила больше не искажаются.
- Исправлен перевод страниц на кириллице, CJK и арабском: размер батча теперь учитывает URL-кодирование (исключая HTTP 414), а служебные записи транслитерации Google больше не сбрасывают перевод батча.
- Повышена стабильность Hysteria2 и маршрутизации прокси: добавлен таймаут открытия QUIC-потока, автоматическое переподключение после смены сети/сна, исправлены IPv4-mapped CIDR и IPv6 в скобках, ускорен `site_key` без выделений памяти.
- Ограничен размер пачки проверок вкладок при нехватке памяти (до 8 за проход), убран двойной разбор URL при создании вкладки и сделана атомарная выдача ID вкладок.

## 0.3.11

<!-- highlight-ru: Диагностические страницы chrome:// и стабильность релизов -->
<!-- highlight-en: Fix chrome:// diagnostic pages and update relaunch check -->

- Исправлено открытие диагностических страниц движка (`chrome://gpu`, `chrome://version`, `chrome://media-internals`, `chrome://webrtc-internals`) и добавлена `chrome://components` для проверки Widevine CDM (раньше адреса переписывались в `edge://`, который CEF не поддерживает).
- Исправлена остановка дочерних процессов CEF в проверке перезапуска после дельта-обновления (`scripts/check-relaunch.ps1`), из-за которой срывалась публикация релизов на Windows.

## 0.3.10

<!-- highlight-ru: Двухшаговый вход, исправления Rutube/YouTube и загрузок -->
<!-- highlight-en: Two-step login autofill, Rutube/YouTube and download fixes -->

- Улучшен менеджер паролей: распознаётся первый шаг двухшаговых форм входа (Google, Яндекс ID, VK ID, Иви, Ozon), запоминается логин между шагами, а автозаполнение отправляет `InputEvent` для современных SPA.
- Исправлен скрипт блокировки рекламы на Rutube (кнопка «Пропустить заставку» больше не путается с рекламой) и на YouTube (разрешена ручная пауза после скрытия предупреждения).
- Снижена нагрузка на диск при активных загрузках за счёт троттлинга записей прогресса в SQLite (раз в 250 мс при неизменном состоянии).
- В проверке несохранённых форм защищён доступ к `iframe.contentDocument` для cross-origin и sandboxed фреймов.

## 0.3.9

<!-- highlight-ru: Автоподключение Widevine DRM и совместимость видеоплееров -->
<!-- highlight-en: Widevine DRM auto-staging and video player compatibility -->

- Перед запуском CEF браузер автоматически находит установленный в Windows модуль Widevine CDM (Edge, Chrome, Brave, Vivaldi, Яндекс Браузер) и подключает его в профиль для воспроизведения защищённого видео (Иви, Кинопоиск, Okko и др.).
- Добавлено запоминание разрешений для защищённого контента (`protected_media`), встроенных cookie (`storage_access`, `top_level_storage_access`), захвата указателя/клавиш и локальных служб с локализацией.
- Улучшены скрипты-заглушки блокировщика: видеоплееры с Google IMA получают мгновенный `adError` вместо ожидания, добавлены заглушки `gpt.js` и `Ya.Context.AdvManager` (РСЯ/AdFox), поддержан `mc.yandex.com`.
- На IO-потоке CEF пропущено создание `ResourceRequestHandler` для подресурсов при выключенном фильтре.

## 0.3.8

<!-- highlight-ru: Ускорение блокировщика рекламы и снижение нагрузки на CPU -->
<!-- highlight-en: Faster ad blocker with zero-allocation request checks -->

- Убраны лишние выделения строк на каждый сетевой запрос в `FilterSet` и `NetRules` при проверке правил блокировки рекламы и трекеров.
- В косметических фильтрах добавлен ранний выход для сайтов без правил (без создания временных `HashSet`) и дедупликация исключённых поддоменов.

## 0.3.7

<!-- highlight-ru: Ускорение VLESS gRPC, WebSocket и XHTTP без лишних копий -->
<!-- highlight-en: Faster VLESS gRPC, WebSocket and XHTTP transports -->

- Устранены двойные копирования пакетов и пофреймовые сдвиги буферов в транспортах VLESS gRPC, WebSocket и HTTP/2 (XHTTP).
- В `OuterIo` переиспользуется буфер чтения сокета (16 КБ) вместо выделения памяти на каждый вызов `poll_read`, включая `Poll::Pending`.

## 0.3.6

<!-- highlight-ru: Ускорение прокси, закладок и перевода, исправление IPv6 -->
<!-- highlight-en: Faster proxy, bookmarks and translate, IPv6 fixes -->

- Убраны квадратичные операции и лишние выделения памяти при построении дерева закладок, в цикле приёма VLESS, прокси-шлюзе и разборе ответов переводчика.
- Исправлена обработка IPv6-адресов в квадратных скобках в `format_endpoint`, прямых TCP/TLS-подключениях и SOCKS5, а также убрано лишнее выделение буфера ответа SOCKS5.

## 0.3.5

<!-- highlight-ru: Оптимизация памяти, SQLite, загрузок и Hysteria2 -->
<!-- highlight-en: Memory, SQLite, downloads and Hysteria2 fixes -->

- Устранены утечки слотов Hysteria2 и резерваций имён загрузок при разном регистре на Windows, исправлена обработка IPv6-скобок и `Content-Range`.
- Добавлены индексы SQLite для частых запросов загрузок и сохранённых паролей, убраны лишние выделения памяти в `performance`.
- Улучшены распознавание полей логина в менеджере паролей, защита таймеров засыпания вкладок от обратного скачка часов и сохранение известного размера загрузки.

## 0.3.4

<!-- highlight-ru: Быстрые окна расширений и обновлённые вкладки -->
<!-- highlight-en: Faster extension popups and refreshed tabs -->

- Окна расширений, в том числе CYBERSHOKE Enhancer, могут отрисовать первый кадр без ожидания тайм-аута. Вкладки с прокси используют отдельные окна и счётчики расширений.
- Обновлены оформление активной вкладки, адресная строка и анимации значков. На новой вкладке видны дата и день недели. Нажатие на процент масштаба в меню возвращает обычный размер страницы.
- Исправлена проверка перезапуска после обновления. Проверка сайтов отличает запрос подтверждения от пустой страницы.

## 0.3.3

<!-- highlight-ru: Окна расширений с прокси и обновлённые вкладки -->
<!-- highlight-en: Extension windows with proxies and refreshed tabs -->

- Окна расширений и счётчики на панели разделены по сетевым контекстам. Для вкладок с прокси браузер открывает отдельный мост расширения и освобождает его после закрытия вкладок и окон.
- Активная вкладка выделена цветом, кнопка новой вкладки и значки сайтов реагируют на наведение без смещения области клика. Учитываются настройки анимации.
- Нажатие на процент масштаба в главном меню сбрасывает масштаб. На новой вкладке рядом с приветствием показаны день недели и дата.
- Самотест отличает загрузку содержимого публичных страниц от запроса подтверждения личности. Добавлена проверка первого кадра скрытых окон расширений.

## 0.3.2

<!-- highlight-ru: Быстрее открываются окна расширений -->
<!-- highlight-en: Faster extension popups -->

- Окна расширений, которые ждут первого кадра перед отрисовкой, открываются без ожидания тайм-аута. Проверено на CYBERSHOKE Enhancer 1.0.60.
- Нажатие на значок расширения без всплывающей страницы сохраняет исходную вкладку и её сетевой контекст. Расширение не получает доступ к своим окнам в другом контексте.

## 0.3.1

<!-- highlight-ru: Надёжнее загрузки и тихая установка -->
<!-- highlight-en: More reliable downloads and silent setup -->

- Скрытое окно менеджера расширений остаётся открытым на время загрузки, чтобы Chromium не остановил передачу при закрытии последнего окна Chrome.
- При отмене больше не появляется сообщение об успешной загрузке. История сохраняет последние полученные данные о размере, а перевод системных часов назад не останавливает обновление прогресса.
- Обычные и приватные окна управляют только загрузками своего режима.
- При проверке фоновых вкладок браузер повторно использует память для очереди действий.
- Тихая установка и удаление возвращают ошибку, если исполняемый файл занят. Интерактивный установщик по-прежнему предлагает повторить попытку.
- Улучшена диагностика защищённого видео. Widevine в чистом профиле остаётся недоступным.

## 0.3.0

<!-- highlight-ru: Новые темы и плавное движение вкладок -->
<!-- highlight-en: Refreshed themes and smoother tabs -->

- Обновлены тёмная и светлая темы, адресная строка, меню и внутренние страницы. На новой вкладке фон стал мягче.
- При закрытии вкладки соседние вкладки плавно занимают её место. Настройка уменьшения движения в системе отключает анимацию и задержки появления.
- Название прокси, счётчики и основные кнопки стали контрастнее. Фон при запуске совпадает с выбранной темой.
- Поиск по вкладкам и истории через Ctrl+Shift+A учитывает неполные совпадения. В приватном окне результаты ограничены приватными вкладками.
- Диагностика различает поддержку защищённого видео в MP4 и WebM. Воспроизведение с Widevine по-прежнему не гарантируется.

## 0.2.3

<!-- highlight-ru: Загрузки и перенос вкладок между окнами -->
<!-- highlight-en: Downloads and moving tabs between windows -->

- Исправлено обновление прогресса при открытии списка загрузок. После получения всех байтов появляется статус «Завершение». Кнопка подтверждения из старого движка больше не появляется.
- При переносе вкладки в другое окно сохраняется очередь «Сохранить как». Если Windows отклоняет перенос, вкладка остаётся в исходном окне.
- После отмены загрузки освобождается зарезервированное имя. Длинные имена с эмодзи сокращаются с учётом ограничений Windows.
- Для пользователей 0.2.1 в выпуск также входят восстановление загрузок, защита заполненных форм от выгрузки и исправления щита из сборки 0.2.2.
- Проверки Windows охватывают обновление с сохранением профиля, метку «из интернета», Client Hints, cookies и смену источника видео в WebRTC.
- **Ограничение.** В чистом профиле Windows недоступен Widevine. Защищённые фильмы и сериалы, в том числе на Иви, могут не воспроизводиться даже при поддержке H.264 и AAC.

## 0.2.2

<!-- highlight-ru: Защита черновиков и восстановление загрузок -->
<!-- highlight-en: Draft protection and download recovery -->

- При повторной попытке загрузки сохраняются выбранное имя файла и запись о предыдущем сбое. Активную или приостановленную загрузку нельзя случайно убрать из списка.
- Вкладки с выбранными вложениями и заполненными полями во вложенных формах и открытых компонентах Shadow DOM защищены от автоматической выгрузки.
- После отключения щита скрытые фильтром элементы возвращаются без перезагрузки, в том числе во встроенных фреймах.
- Исправлены перетаскивание вкладок при изменённом User-Agent и положение панели выделения текста в Windows.
- Перед выпуском проверяются декодирование видео и звука, работа веб-приложений и сохранность профиля и закладки при обновлении с предыдущей версии.

## 0.2.1

<!-- highlight-ru: Прерванные загрузки можно продолжить -->
<!-- highlight-en: Interrupted downloads can be resumed -->

- При обрыве Velocity показывает причину и кнопку «Продолжить». Ошибка видна и при обрыве до создания файла.

## 0.2.0

<!-- highlight-ru: Жёсткий блокировщик рекламы и настройка фильтров -->
<!-- highlight-en: Stronger ad blocker and filter settings -->

- Добавлены подписки AdGuard Russian, uBlock Filters и uBlock Quick Fixes (включены по умолчанию).
- Усилена блокировка видеорекламы на Rutube, YouTube и VK: перехват ответов плеера, скрытие баннеров и anti-adblock, автопропуск, заглушки для Yandex Metrika, Google IMA и AdFox.
- Настройка списков фильтров и кнопка их обновления добавлены прямо на страницу «Настройки → Приватность».

## 0.1.99

<!-- highlight-ru: Воспроизведение видео H.264 и AAC -->
<!-- highlight-en: H.264 and AAC video playback -->

- Встроенный движок CEF собран с кодеками H.264 и AAC для воспроизведения видео на VK Видео, Rutube и других сайтах.

## 0.1.98

<!-- highlight-ru: Перенос вкладки при потере фокуса -->
<!-- highlight-en: Tab dragging on focus loss -->

- Если отдельное окно с перетаскиваемой вкладкой теряет фокус, метка вставки исчезает, а вкладка остаётся в этом окне.
- Обновление списков фильтров выносит запись кэша из сетевых потоков.

## 0.1.97

<!-- highlight-ru: Надёжнее вырезание текста и обновление фильтров -->
<!-- highlight-en: Safer text cutting and filter updates -->

- Команда «Вырезать» удаляет текст после записи в буфер обмена. Если запись отклонена или выделение успело измениться, текст остаётся в поле.
- Ручное и фоновое обновления используют одну загрузку для каждого списка фильтров, чтобы временные файлы не конфликтовали.

## 0.1.96

<!-- highlight-ru: Фильтры рекламы и восстановление вкладок -->
<!-- highlight-en: Ad filter lists and session restoration -->

- Подписки EasyList и RuAdList с кэшем и обновлением раз в четыре дня, управление на странице приватности.
- Блокировка адресов по правилам Adblock, скрытие элементов страниц и пропуск рекламы YouTube.
- Меню редактирования по правому клику в полях панели и всплывающих окон.
- Переключатель восстановления вкладок прошлого сеанса в настройках вкладок.
- Самотест проверяет блокировку адресов и скрытие элементов в CEF.

## 0.1.95

<!-- highlight-ru: Быстрее через прокси, легче спящие вкладки -->
<!-- highlight-en: Faster through proxies, lighter sleeping tabs -->

- **Страницы через прокси открываются быстрее**: «входная дверь» шлюза,
  через которую идут все соединения движка, когда в профиле есть прокси или
  правила, больше не задерживает мелкие записи (алгоритм Нейгла выключен, как
  уже было на остальных сокетах) и копирует данные блоками по 64 КБ вместо
  8 КБ.
- **Спящие вкладки занимают меньше памяти**: перед заморозкой фоновой
  вкладки её процессу сообщается о нехватке памяти, как это делает система, и
  он освобождает то, что может восстановить (декодированные изображения,
  кэши), ничего не отнимая у самой страницы.
- Проверка запуска в CI больше не принимает строку состояния Chromium
  («Ожидание ответа…») за лишнее окно.

## 0.1.94

<!-- highlight-ru: Быстрые обновления: только изменённое -->
<!-- highlight-en: Fast updates: only what changed -->

- **Обновление скачивает только изменившиеся файлы**, как Chrome: обычно
  это `velocity.exe`, около 6 МБ вместо установщика больше 100 МБ. Каждый
  файл сверяется с опубликованным списком `update-manifest.json`, список —
  с `SHA256SUMS.txt`; файлы подменяются при перезапуске, до начала работы
  браузера, а при любой ошибке всё возвращается как было и в следующий раз
  скачивается установщик целиком. Работает для обновлений с этой версии
  на следующие.
- **Предпросмотр ссылки** увеличивается кнопкой в его заголовке и
  возвращается к прежнему размеру.
- **Защищённое видео (DRM)**: движок снова скачивает модуль Widevine (раньше
  его загрузка была выключена вместе с обновлением компонентов Chromium), и
  онлайн-кинотеатры и лицензионные сериалы смогут воспроизводиться.
- **Быстрее и экономнее**: каждая страница интерфейса загружает только свой
  язык (−290 КБ скрипта на документ); загрузчик самого браузера разбирает
  ответы по частям за один проход (раньше большой ответ разбирался заново
  после каждых 4 КБ); выключены фоновые службы Chromium, которых в браузере
  нет: поиск Cast-устройств в локальной сети и загрузка моделей Google.

## 0.1.93

<!-- highlight-ru: Закрыть дубликаты вкладок -->
<!-- highlight-en: Close duplicate tabs -->

- **«Закрыть N дубликатов»** в меню вкладки: закрываются вкладки с той же
  страницей, что уже открыта в другой (часть адреса после `#` не в счёт).
  Остаётся вкладка на экране или та, на которой открыто меню; закреплённые
  вкладки и новые вкладки не трогаются. Пункт есть, только когда дубликаты
  есть.

## 0.1.92

<!-- highlight-ru: Сохранение страницы в PDF -->
<!-- highlight-en: Save a page as PDF -->

- **«Сохранить как PDF»** в меню по правому щелчку на странице (под
  «Снимком страницы»): документ страницы, как при печати, с фоном,
  сохраняется в «Загрузки» под именем сайта.

## 0.1.91

<!-- highlight-ru: Картинка в картинке -->
<!-- highlight-en: Picture in picture -->

- **«Картинка в картинке»** в меню вкладки (правый щелчок по вкладке с
  веб-страницей): видео страницы — то, что играет, или самое крупное —
  открывается в плавающем окне поверх других окон, без щелчка по странице.
  Повторный выбор возвращает его. Если видео нет или сайт запрещает это,
  браузер так и говорит.

## 0.1.90

<!-- highlight-ru: Режим чтения из меню страницы -->
<!-- highlight-en: Reader view from the page's menu -->

- **«Режим чтения»** в меню по правому щелчку на странице (над «Снимком
  страницы»), с подсказкой F9.
- **Шапка предпросмотра ссылки** показывает иконку сайта.
- Версия 0.1.89 не была опубликована: самотест нашёл, что новый пункт меню
  принимался за пункт ссылки; проверка исправлена.

## 0.1.89

<!-- highlight-ru: Режим чтения из меню страницы -->
<!-- highlight-en: Reader view from the page's menu -->

- **«Режим чтения»** в меню по правому щелчку на странице (над «Снимком
  страницы»), с подсказкой F9.
- **Шапка предпросмотра ссылки** показывает иконку сайта.

## 0.1.88

<!-- highlight-ru: Справочник горячих клавиш -->
<!-- highlight-en: A reference of keyboard shortcuts -->

- **Горячие клавиши** перечислены в «Настройки → Вкладки и память»: вкладки,
  поиск по вкладкам, адресная строка, поиск, режим чтения (F9), Link Peek,
  масштаб, снимок, звук, прокси, очистка, полный экран.
- **Заметки:** кнопка «Копировать все заметки» — каждая со страницей,
  откуда взята.

## 0.1.87

<!-- highlight-ru: Громкость запоминается для сайта -->
<!-- highlight-en: Volume is kept for each site -->

- **Громкость запоминается для сайта**, как масштаб: выставили 200% на
  сайте — его новые вкладки открываются с тем же уровнем, а переход на
  другой сайт возвращает его уровень (или 100%). 100% забывается; в
  приватном окне ничего не запоминается; очистка истории стирает и это.
- **Исправлено:** новая вкладка сайта не получала масштаб, выбранный для
  этого сайта.

## 0.1.86

<!-- highlight-ru: Предпросмотр ссылки из её меню -->
<!-- highlight-en: Preview a link from its menu -->

- **«Предпросмотр ссылки»** в меню по правому щелчку на ссылке открывает
  её в Link Peek — без зажатой клавиши (пункт есть, пока Link Peek включён
  в настройках).

## 0.1.85

<!-- highlight-ru: Конвертация валют в панели выделения -->
<!-- highlight-en: Currency conversion in the selection bar -->

- **Панель выделения переводит суммы в вашу валюту:** «$100», «100 USD»,
  «50 €», «1 000 руб.» — кнопка «→ RUB» (валюта курсов новой вкладки)
  показывает сумму по курсу на сегодня, второй щелчок копирует её. Курс
  запрашивается только по щелчку.

## 0.1.84

<!-- highlight-ru: Режим чтения по F9 -->
<!-- highlight-en: Reader view with F9 -->

- **Режим чтения.** F9 или кнопка с книгой рядом с «Перевести страницу» в
  главном меню показывает статью без меню, рекламы и комментариев: заголовок,
  автор, время чтения, текст, картинки и ссылки. Шрифт крупнее или мельче,
  светлая, сепия или тёмная тема (запоминаются). F9 ещё раз или Esc —
  обратно к странице.
- **Панель выделения:** выделенный адрес сайта (`github.com/user/repo`,
  `пример.рф`) можно открыть в новой вкладке одной кнопкой.

## 0.1.83

<!-- highlight-ru: Прокси со слешем в пароле вставляется -->
<!-- highlight-en: Proxies with a slash in the password paste -->

- **Вставка прокси строкой:** пароль может содержать `/`
  (`user:pa/ss@host:port`, `host:port:user:x/y`).

## 0.1.82

<!-- highlight-ru: Заметки в приватном окне без следов -->
<!-- highlight-en: Private notes leave no trace -->

- **Приватное окно:** «В заметки» сохраняет только текст — без адреса и
  заголовка страницы, откуда он взят.

## 0.1.81

<!-- highlight-ru: Предпросмотр ссылок и умное выделение текста -->
<!-- highlight-en: Link previews and smart text selection -->

- **Предпросмотр ссылок (Link Peek).** Наведите указатель на ссылку и
  удерживайте Shift (или Alt — в настройках): страница откроется в окне
  поверх вкладки, тем же маршрутом и с теми же правилами прокси. Вкладка
  под ним не меняется; «Открыть во вкладке» делает из предпросмотра
  вкладку без повторной загрузки. Закрывается кнопкой, Esc, щелчком по
  странице за ним; F5, «Назад» и Ctrl+W в нём относятся к нему.
- **Умное выделение.** У выделенного текста — панель «Копировать»,
  «Найти», «Перевести» (перевод прямо в панели), «В заметки». Выражения
  (`125 * 4 + 10`, `15% от 80`) вычисляются сразу (без выполнения кода
  страницы), величины (`5 км`, `100 °F`, `2,5 кг`, `1.5 GB`) переводятся
  в другие единицы; щелчок по значению копирует его.
- **Заметки**: сохранённый текст с адресом страницы; список — кнопкой у
  пункта «Закладки» главного меню.
- **Исправлено: иконки сайтов часто не загружались.** Браузер пробовал
  только первую иконку, которую называет страница (нередко SVG, которую
  движок не рисует, или удалённый файл); теперь пробуются следующие и
  `/favicon.ico` сайта. Неудачная загрузка больше не стирает уже известную
  иконку, а иконка с `http` на странице `https` запрашивается по `https`.
- **Прокси вставляется строкой целиком** в поле «Адрес»:
  `login:password@host:port`, `socks5://login:password@host:port`,
  `host:port:login:password`, `host:port`, IPv6 в скобках — тип, адрес,
  порт, имя и пароль заполняются сами (SOCKS4 браузер не поддерживает и
  так и говорит).
- **Регулятор громкости**: ниже 100% не перебивает собственный регулятор
  плеера сайта при смене трека.
- **Правила сайтов**: список, вставленный через пробелы или точку с
  запятой, читается как несколько сайтов; адрес с логином
  (`https://user:pass@host/`) даёт имя сайта. Строка прокси
  `host:port:login:password` с `@` в пароле вставляется.

## 0.1.80

<!-- highlight-ru: Пресеты сайтов для правил прокси и рабочая громкость вкладки -->
<!-- highlight-en: Site presets for proxy rules, and a tab volume that works -->

- **Пресеты в «Правилах для сайтов».** Кнопка «Пресеты» рядом с
  «Добавить правило» открывает готовые списки сайтов по категориям:
  видео (YouTube), нейросети (ChatGPT, Gemini, Claude, Grok, Perplexity,
  Midjourney, Suno, ElevenLabs, Cursor / Copilot и «Все нейросети»),
  соцсети и мессенджеры, музыка и контент, работа и утилиты. Их можно
  добавить отдельными правилами (заметка — название пресета) или
  объединить в одно правило без повторов, сразу с маршрутом и прокси.
- **Быстрая вставка пресета** в окне «Добавить правило»: сайты пресета
  дописываются после введённых, без повторов; пустая заметка получает
  его название.
- **Заметка правила видна в списке** — заголовком над его сайтами, даже
  когда список свёрнут.
- **Исправлено: регулятор громкости вкладки не работал у части
  пользователей.** Громкость теперь меняется и у плеера, встроенного с
  другого сайта; ниже 100% работает сразу, без клика по странице и для
  видео с чужих серверов; усиление выше 100%, заданное до клика по
  странице, включается при первом клике само.

## 0.1.79

<!-- highlight-ru: Окна расширений открываются всегда -->
<!-- highlight-en: Extension windows always open -->

- **Исправлено: окна расширений (например, Bitwarden) иногда не
  появлялись** — открывались за пределами экрана. Движок заново ставит
  расширению свои API, когда оно просыпается (через полминуты простоя он
  его усыпляет) и когда другое расширение ставится или удаляется; теперь
  Velocity каждый раз возвращает свои.
- **Счётчик на значке расширения** (например, число заблокированного у
  Adblock Plus и uBlock) показывается для открытой вкладки, как в Chrome,
  а не последний поставленный для любой.
- Проверено на расширениях из Chrome Web Store: окна Bitwarden, uBlock
  Origin Lite, Adblock Plus и Dark Reader открываются с панели и
  отрисовываются.

## 0.1.78

<!-- highlight-ru: С расширениями браузер больше не грузит процессор -->
<!-- highlight-en: Extensions no longer keep the processor busy -->

- **Исправлено: с расширениями браузер тормозил и подвисал.** Счётчик на
  значке расширения (Adblock Plus, uBlock Origin Lite и другие) после
  первой же установки ставился снова и снова, без конца — около 2000 раз в
  секунду, на целое ядро процессора, пока браузер открыт. Теперь — один
  раз. С четырьмя расширениями из Chrome Web Store браузер в простое
  тратит меньше 1 % процессора.
- **Исправлено: с расширениями браузер закрывался 10 секунд** и
  завершался как после сбоя (отсюда «Velocity был закрыт неожиданно»).
  Теперь закрывается за доли секунды и в порядке.
- **Окна расширений** (например, Bitwarden) иногда открывались окном
  движка за пределами экрана — когда у расширения менялись права на
  сайты. Теперь всегда открываются окнами Velocity.
- Панель расширений не перерисовывается, когда значок не изменился.

## 0.1.77

<!-- highlight-ru: Страницы больше не ждут секунду после паузы -->
<!-- highlight-en: Pages no longer wait a second after a pause -->

- **Исправлено: страница, открытая после паузы, иногда ждала около
  секунды.** Движок просит браузер о работе не всегда; пока страница
  грузится или браузер только что что-то у движка попросил, браузер
  теперь возвращается к нему каждые 33 мс, как эталонный клиент CEF, — и
  только в настоящем простое реже. Самотест открывает страницу после
  простоя восемь раз подряд: 42–88 мс.
- **Исправлено: после «Назад», «Вперёд», «Обновить» или «Домой» на
  панели пробел и Page Down не прокручивали страницу** — клавиатура
  оставалась на панели. Теперь, как в Chrome, эти кнопки и закладки с
  панели отдают её странице.
- **Проверки стали строже:** каждая сборка проверяет плавность прокрутки
  колесом, отклик после простоя, дюжину вкладок разом (и что их процессы
  завершаются), настоящие сайты и расширения из Chrome Web Store на них,
  и проваливается, если браузер хоть раз не отвечал 2 секунды.

## 0.1.76

<!-- highlight-ru: Меню расширений не теряет выбор с клавиатуры -->
<!-- highlight-en: The extensions menu keeps its keyboard choice -->

- **Исправлено: в меню расширений сбрасывалась строка, выбранная
  стрелками,** если список обновлялся в этот момент (например, после
  закрепления расширения) — и Enter ничего не делал.
- **Журнал зависаний полнее:** если браузер перестаёт отвечать из-за
  работы движка, это тоже записывается — с тем, чем он был занят. Отчёт
  можно отправить из настроек.

## 0.1.75

<!-- highlight-ru: Движок больше не замирает между шагами -->
<!-- highlight-en: The engine no longer stalls between steps -->

- **Исправлено подвисание: страницы грузились рывками, кнопки будто не
  срабатывали.** Движок заранее говорит браузеру, когда к нему вернуться
  за работой; если он переносил срок, браузер помнил старый, а новый
  терял — и движок стоял до секунды на каждой такой потере. Теперь
  браузер следует последнему сроку, как того требует CEF.

## 0.1.74

<!-- highlight-ru: Загрузка страницы не сбивает ввод адреса -->
<!-- highlight-en: Page loads no longer interrupt typing an address -->

- **Исправлено: загружающаяся страница забирала клавиатуру у адресной
  строки** — набранный текст пропадал, строка закрывалась. Теперь, как в
  Chrome, страница получает клавиатуру только когда вы переходите к ней.

## 0.1.73

<!-- highlight-ru: В адресной строке снова можно печатать -->
<!-- highlight-en: Typing in the address bar works again -->

- **Исправлено: после щелчка по адресной строке нельзя было печатать.**
  Через полсекунды после щелчка браузер готовил в фоне страницу для
  следующей вкладки, и движок отдавал ей клавиатуру — строка тут же
  закрывалась. Страницы, которые создаются в фоне, больше не забирают
  ввод и вообще не получают фокус, пока их не видно.
- **Удаление расширения** надёжнее: если движок прерывал загрузку его
  прощальной страницы, расширение оставалось установленным; теперь
  браузер повторяет попытку.

## 0.1.72

<!-- highlight-ru: Никаких лишних окон расширений при запуске -->
<!-- highlight-en: No stray extension windows at startup -->

- **Исправлено: при запуске открывались пустые окна расширений** (например,
  «Velocity» или окна служебных страниц расширений) и забирали себе ввод с
  клавиатуры — из-за этого нельзя было писать в адресной строке.
  Страницы, которые расширение открывает само при обновлении, больше не
  открываются окнами; сайты из них открываются вкладками, как в Chrome.
- **Исправлено подвисание:** страница иногда не грузилась, а кнопки
  панели как будто ничего не делали — движок пропускал заказанную работу и
  ждал до пяти секунд.
- **Большое серое окно Chrome** от расширения больше не показывается:
  браузер прячет его на каждом этапе загрузки и закрывает пустое через
  секунду.

## 0.1.71

<!-- highlight-ru: Обновления и значки расширений, без перезагрузки вкладок -->
<!-- highlight-en: Extension updates and badges, no tab reloads -->

- **Обновления расширений.** На странице расширений появилась кнопка
  «Проверить обновления»: браузер спрашивает Chrome Web Store, есть ли
  новые версии, и отмечает их; «Обновить» показывает, что расширение
  просит, прежде чем установить.
- **Значки расширений на панели:** счётчики (например, число
  заблокированного), их цвет и подсказки; щелчок по кнопке расширения без
  окна передаётся самому расширению.
- **Включение и выключение расширения больше не перезагружает вкладки.**
- **Безопасность:** окно, которое расширение открывает само, ходит в сеть
  только через прокси своей вкладки — или не ходит вовсе.

## 0.1.70

<!-- highlight-ru: Меньше нагрузки в фоне и компактнее установщик -->
<!-- highlight-en: Lower idle CPU, smaller installer, and security hardening -->

- **Меньше нагрузки в фоне и памяти.** Цикл движка больше не просыпается
  четыре раза в секунду при простое, скрытые вкладки сразу переводятся в
  фоновый режим, а при нехватке памяти запасная вкладка не создаётся и
  освобождается.
- **Компактнее установщик и архив:** в дистрибутив попадают только нужные
  локали движка (`en-US`, `en-GB`, `ru`, `uk`) без лишних служебных файлов,
  а сжатие установщика и ZIP усилено.
- **Безопасность и изоляция:** автообновление проверяет размер установщика,
  отсекает пререлизы и потоково сверяет SHA-256 вне потока интерфейса;
  открытие и очистка загрузок изолированы между обычными и приватными
  окнами; HTTP-запросы значков со страниц HTTPS и сообщения автозаполнения
  из вложенных фреймов отбрасываются; восстановление после сбоя больше не
  стирает куки и историю; ротация `supervisor.log` ограничена 512 КБ.
- **Расширения и интерфейс:** поддержка `./`-путей и параметров запроса в
  манифестах, режим доступа «По нажатию», запасной выбор значка,
  синхронизация прокси перед открытием страницы расширений, рабочий мост
  автозаполнения паролей на CEF, внешние ссылки (`mailto:` и др.), индикатор
  перевода страницы, доступность (ARIA и `prefers-reduced-motion`).
- **Исправлено падение вкладки** при возврате к давно открытой
  (замороженной) вкладке в 0.1.69: страница снова продолжает с того же
  места.
- **Нет серых и тёмных прямоугольников** при включённых расширениях:
  окна Chrome, которые расширение открывает само, больше не видны.
- **Окно passkey Bitwarden** открывается окном расширения и тогда, когда
  вызов не дошёл до моста Velocity (вкладка с прокси).
- **Автозаполнение форм и сохранение паролей движком** включаются и
  выключаются в настройках на новом движке.

## 0.1.69

<!-- highlight-ru: Фоновые вкладки замораживаются, а не выгружаются -->
<!-- highlight-en: Background tabs freeze instead of reloading -->

- **Фоновые вкладки замораживаются, как в Chrome.** Давно открытая
  вкладка больше не выгружается целиком: её страница замирает (скрипты и
  таймеры останавливаются, память освобождается), а при возврате
  продолжает с того же места — без перезагрузки и без потери введённого.
- **Защита от отслеживания работает на новом движке.** «Строгая»
  блокирует сторонние cookie и просит сайты не следить; известные трекеры
  на всех уровнях блокирует фильтр Velocity.
- **Быстрее запуск:** панель браузера загружается раньше — фоновая
  подготовка ждёт, пока она будет готова.
- **Файлы, которые скачивает само расширение,** попадают в папку загрузок
  Velocity.
- **Меню:** пункты появляются каскадом один раз; при поиске по вкладкам
  строки больше не «мигают».
- Отрыв вкладки: окно следует за курсором, только пока кнопка нажата.

## 0.1.68

<!-- highlight-ru: Никаких чужих окон Chrome поверх браузера -->
<!-- highlight-en: No stray Chrome panels over the browser -->

- **Исправлено зависающее окно загрузок.** Когда расширение скачивало
  файл, поверх всех окон могла появиться панель загрузок Chrome, которую
  нельзя было закрыть. Теперь её нет: загрузки показывает только Velocity.
- **Нет тёмных прямоугольников** после включения расширения: вкладки,
  созданные заново, остаются скрытыми, пока их не откроют.
- **Движок не ходит в сеть сам по себе:** выключены поиск устройств Cast
  в локальной сети, отправка сведений о формах в Google и другие фоновые
  службы Chromium.
- **Страница «Производительность»** различает процессы движка: страницы,
  расширения, графику, сеть.

## 0.1.67

<!-- highlight-ru: Плавные анимации вкладок, меню и настроек -->
<!-- highlight-en: Smoother tabs, menus and settings -->

- **Вкладки доезжают на место.** Отпущенная вкладка плавно встаёт в новое
  место, а не перескакивает; так же двигаются вкладки, переставленные из
  меню.
- **Меню раскрываются каскадом:** пункты появляются один за другим.
- **Уведомления плавно исчезают,** когда их время вышло; по клику или
  клавише — сразу.
- **Звезда закладки «подпрыгивает»,** когда страница добавлена.
- **Переключатели и выбор вариантов в настройках:** цвет переключателя
  перетекает, ползунок пружинит, подсветка варианта («Тёмная», «Светлая»…)
  переезжает к выбранному.

## 0.1.66

<!-- highlight-ru: Вкладку можно вытянуть из окна, не отпуская -->
<!-- highlight-en: Tear a tab off into a window as you drag -->

- **Вкладка отрывается сразу.** Стоит вытянуть вкладку из полосы — она
  тут же становится окном, которое едет за курсором по всему экрану, пока
  кнопка нажата. Отпустите над вкладками другого окна — вкладка встанет
  туда; окно с одной вкладкой перетаскивается за неё целиком.
- **Видно, куда встанет вкладка** в другом окне: место отмечено чертой.
- **Исправлено:** инструменты разработчика (F12) открываются как прежде;
  неактивную вкладку можно перетаскивать.

## 0.1.65

<!-- highlight-ru: Исправления расширений и перетаскивания вкладок -->
<!-- highlight-en: Fixes for extensions and tab dragging -->

- **Нет чёрных квадратов.** После включения расширения в углу экрана
  больше не остаются чёрные квадраты служебных страниц.
- **Окна расширений — во вкладках.** Страницы, которые расширение
  открывает само (приветствие, настройки, ссылки), открываются вкладкой
  Velocity, а не отдельным окном «about:blank - Chromium».
- **Перетаскивание вкладки не зависает,** если во время него нажать
  клавишу Windows или переключиться на другое окно.
- **Вкладку видно по всему экрану.** Вытянутая из полосы вкладка следует
  за курсором и за пределами окна — видно, куда её вернуть или где
  откроется новое окно.

## 0.1.64

<!-- highlight-ru: Velocity на своём движке — комплектном Chromium -->
<!-- highlight-en: Velocity on its own engine, a bundled Chromium -->

- **Свой движок.** Браузер работает на комплектном Chromium 158. Всё
  вокруг страницы рисует сам Velocity: загрузки, вопросы сайтов (`alert`,
  `confirm`, вход по паролю), строка состояния, выбор файлов — в стиле
  браузера.
- **Расширения на новом движке.** Установленные расширения ставятся в
  профиль движка сами при первом запуске; работают на сайтах, в окнах
  расширений и во вкладках с прокси. Фоновые запросы расширений идут через
  прокси своего профиля. Можно ограничить расширение выбранными сайтами.
- **Проверено самотестом на Windows:** 54 проверки, ни одного падения.
- **Входы на сайты сохраняются.** При первом запуске cookies прежнего
  профиля переносятся в профиль нового движка; история, закладки, пароли
  Velocity и расширения остаются как были.
- **Известное ограничение.** Восстановление после аварийного завершения
  самого браузера — при следующем запуске.
- Установщик стал больше (около 100 МБ): движок поставляется с браузером.

## 0.1.63

<!-- highlight-ru: Обновление интерфейса и подготовка к своему движку -->
<!-- highlight-en: Refreshed interface; ready for its own engine -->

- **Интерфейс.** Анимированное северное сияние и «стеклянные» поиск и
  плитки на новой вкладке; плавное открытие, закрытие и отрыв вкладок;
  карточка вкладки при наведении; отклик кнопок и меню.
- **Удобство.** Клавиша «/» ставит курсор в поиск на страницах браузера.
- **Обновление.** Браузер принимает установщики большего размера: следующая
  версия, на своём движке, придёт обновлением.

## 0.1.62

<!-- highlight-ru: Предварительная сборка на комплектном Chromium через CEF -->
<!-- highlight-en: Portable Chromium preview powered by bundled CEF -->

- **Предварительная Windows x64 сборка CEF.** Комплектный Chromium
  158.0.8127.108, ресурсы и локализации в переносимом архиве.
- **Свой интерфейс браузера на CEF.** Проверены загрузки, внутренние
  страницы, прокси вкладок и защита WebRTC, приватная история, выгрузка
  фоновых вкладок и перезагрузка вкладки после сбоя renderer.
- **Сведения о движке.** Страница «О программе» получает название движка
  и версию Chromium у работающего браузера. Диагностика CEF проверяет
  комплектный движок, её watchdog сохраняет ограничение времени.
- **Ограничения предварительного выпуска.** Выполнение расширений в CEF,
  восстановление после завершения основного процесса и установка на чистой
  Windows ещё требуют завершения и проверки. В самотесте этой сборки
  46 успешных проверок, два падения и три пропуска. Нагрузка в простое
  составила 10,3 % одного ядра при пороге проверки 10 %.

## 0.1.61

<!-- highlight-ru: Одно окно загрузок — движка; зависания точнее в отчётах -->
<!-- highlight-en: One downloads window - the engine's; stalls named in reports -->

- **Одно окно загрузок.** Список загрузок — окно движка (WebView2): оно
  открывается само, когда начинается скачивание, в правом верхнем углу
  страницы, и там же решается судьба программ, которые придерживает
  SmartScreen. Кнопка загрузок и Ctrl+J открывают то же окно; второй список
  Velocity поверх него больше не показывается. Записи, папка, пауза,
  продолжение и отмена остаются за Velocity.
- **Обновление не предлагает предварительные сборки** стабильной версии.
- **Отчёты о зависаниях точнее** (#17): называют событие или этап, который
  держал браузер (прогон окон, запасной вид, память, сохранение сессии),
  а долгое создание вида движком пишется в журнал.
- **Снимок страницы** пишется на диск в отдельном потоке и не держит окно.

## 0.1.60

<!-- highlight-ru: Окно загрузок движка и панель Velocity не накладываются -->
<!-- highlight-en: Never two lists of downloads over each other -->

- **Две панели загрузок — исправлено до конца.** Если открыть панель
  загрузок Velocity, когда окно движка для решения о программе уже открыто,
  окно движка теперь закрывается (у такой загрузки остаётся кнопка
  «Подтвердить»), а открытие окна движка закрывает панель Velocity.
  Самотест проверяет оба направления.
- **«Снимок страницы» в меню правой кнопки** на самой странице.

## 0.1.59

<!-- highlight-ru: Загрузки программ больше не зависают -->
<!-- highlight-en: Program downloads no longer hang -->

- **Загрузка программы больше не «зависает» на «Ждёт подтверждения».**
  Когда SmartScreen придерживает программу (.exe) до решения («скачивается
  редко»), Velocity сам открывает окно движка, где выбирают «Сохранить» или
  «Удалить», и закрывает свою панель загрузок — окна не накладываются.
- **Снимок страницы — Ctrl+Shift+S.** Страница как она видна сохраняется в
  PNG в папку загрузок под именем сайта.
- **Виджеты в настройках.** «Внешний вид» → «Виджеты новой вкладки»:
  переключатель для каждого.
- **Цветные буквы сайтов.** У сайтов без значка буква в истории,
  закладках, вкладках и подсказках своего цвета для каждого сайта.

## 0.1.58

<!-- highlight-ru: Одна панель загрузок вместо двух -->
<!-- highlight-en: One downloads list instead of two -->

- **Две панели загрузок друг над другом.** Когда скачивалась программа,
  которую SmartScreen придерживает до решения, движок открывал свою
  панель загрузок поверх панели Velocity. Теперь его панель открывается
  только по кнопке «Подтвердить» у такой загрузки, а панель Velocity при
  этом закрывается.
- **Значки типов файлов в загрузках.** Вместо одинаковой серой иконки —
  расширение файла на цветной плашке: программы, архивы, изображения,
  видео, музыка, документы.

## 0.1.57

<!-- highlight-ru: Новые виджеты: заметка и курсы валют -->
<!-- highlight-en: New widgets: a note and exchange rates -->

- **Заметка на новой вкладке.** Свой текст до 2000 знаков, сохраняется
  сам через мгновение после последней клавиши и хранится только на этом
  компьютере.
- **Курсы валют.** Доллар, евро и юань в вашей валюте (по умолчанию — в
  валюте языка интерфейса: рубли, гривны или доллары; выбирается в окне
  «Виджеты»). Данные дня от open.er-api.com — без аккаунта, тем же путём,
  что и вкладки; хранятся час.
- Память в виджете нагрузки пишется так, как принято в языке интерфейса
  («9,6 из 16,0 ГБ»).

Как и прежде, ни одного виджета нет, пока вы его не добавите.

## 0.1.56

<!-- highlight-ru: Вкладки переносятся между окнами перетаскиванием -->
<!-- highlight-en: Drag tabs between windows and out into new ones -->

- **Вкладки между окнами.** Вкладку можно утащить с полосы вкладок: где её
  отпустили, там откроется новое окно с ней, а над вкладками другого окна
  она встанет к ним. В меню вкладки есть «Переместить в новое окно».
  Страница при этом не загружается заново, загрузки и состояние вкладки
  переходят вместе с ней. Приватные и обычные окна вкладками не меняются.
- **Меню значка на панели задач.** Правый щелчок по кнопке Velocity на
  панели задач (или в меню «Пуск») предлагает «Новое окно» и «Новое
  приватное окно»; закрепление и закрытие окон остаются за Windows.
- **Загрузки программ больше не «висят».** Скачанный .exe показывался как
  «11,3 МБ из 11,3 МБ» с кнопками паузы навсегда, а в папке оставался
  пустой файл рядом с настоящим «(1)». Движок придерживает программы до
  решения пользователя (SmartScreen), а это решение принимается только в
  его окне загрузок, которое браузер скрывал. Теперь для таких файлов это
  окно не скрывается, а панель загрузок пишет «Ждёт подтверждения» и
  открывает его кнопкой. Пустые файлы для резерва имени больше не
  создаются.
- **Логотип Velocity снова виден** в окне первоначальной настройки, на
  новой вкладке, в «О браузере» и в боковом меню страниц: обработчик
  внутренних адресов не отдавал папку с изображениями.
- **Ссылка на страницу расширения** в «Подробнее»: страница в магазине, из
  которого оно установлено, и сайт разработчика, если его называет
  манифест.
- **«Проверить все прокси»** — отдельная кнопка: прогресс проверки и
  итог — сколько работают, сколько недоступны и сколько с ошибкой.
- **Passkey и ключ безопасности с Bitwarden.** Когда Bitwarden закрывает
  своё окно и отдаёт запрос «другому устройству» (Windows Hello, ключ
  безопасности — как при входе на GitHub), он ждёт, пока страница снова
  получит фокус. Velocity его не возвращала: запрос висел до пяти минут и
  заканчивался «Authentication failed». Теперь после закрытия окна
  расширения фокус возвращается во вкладку. Сам WebAuthn во вкладках
  проверяется самотестом на настоящем WebView2 (регистрация passkey, вход с
  именем ключа и без, отказ для незнакомого ключа) с виртуальным
  аутентификатором движка; с настоящими ключом и Windows Hello проверки не
  было (`docs/LIMITATIONS.md`).
- **Переключатели расширений для сайтов.** Во всплывающем окне расширения
  запрос «активная вкладка текущего окна» возвращал само окно расширения,
  а не открытый сайт, — поэтому переключатель «для этого сайта» (например,
  для YouTube) ничего не менял. Теперь, как в Chrome, расширение получает
  вкладку сайта в окне браузера. С самим Signal Skip не проверялось.
- **Вкладка, перенесённая на другое окно, встаёт точно** между теми двумя
  вкладками, между которыми её отпустили. В меню вкладки, когда окон
  несколько, есть «Переместить в окно: …» для каждого из них.
- **Виджеты на новой вкладке.** Кнопка «Виджеты» в углу добавляет погоду
  выбранного места (Open-Meteo, без аккаунта; запрос идёт тем же путём, что
  и вкладки, — через прокси, если он выбран) и нагрузку на компьютер:
  процессор и память, обновляются раз в две секунды. По умолчанию виджетов
  нет, в приватном окне их не бывает.
- **Поиск по вкладкам — Ctrl+Shift+A.** Список вкладок окна сужается по
  набранным словам из названия или адреса; стрелки выбирают, Enter
  переключает.
- **«Проверить снова неработающие».** После проверки всех прокси одной
  кнопкой перепроверяются только те, что не ответили или ответили ошибкой.

## 0.1.55

<!-- highlight-ru: Окна расширений: выбор passkey в менеджере паролей -->
<!-- highlight-en: Extension windows: picking a passkey in a password manager -->

- **Расширения открывают свои окна.** Движок WebView2 не даёт расширениям
  собственных окон (`chrome.windows`), а менеджеры паролей открывают в
  таком окне выбор и сохранение passkey: Bitwarden из-за этого отвечал
  сайту ошибкой («Authentication failed»). Теперь такие окна открывает
  Velocity: страница расширения появляется в отдельном окне, расширение
  находит его среди вкладок, закрывает и узнаёт, когда его закрыл
  пользователь. В окне — только страницы самого расширения; сайт
  открывается вкладкой. Работает в обычных вкладках (не во вкладках с
  прокси). Уже установленные расширения получают это при первом запуске
  новой версии, данные расширения сохраняются. Проверено самотестом на
  настоящем WebView2 расширением, которое открывает окно так же, как
  Bitwarden для passkey; с настоящим Bitwarden и сохранённым passkey
  проверки не было — подробности и прежний обход в
  `docs/LIMITATIONS.md`, что добавляется в расширение — в
  `docs/SECURITY.md`, «Окна расширений».
- **Сначала HTTPS.** Набранный в адресной строке `http://…` теперь сначала
  открывается по HTTPS, как уже открывался адрес без схемы. Если сайт по
  HTTPS не отвечает или его сертификат не принят, браузер сразу открывает
  его по HTTP и до конца работы больше не пробует для него HTTPS. Не
  касается IP-адресов, `localhost`, имён локальной сети и нестандартных
  портов; ссылки на страницах открываются как есть.
- **Режимы памяти.** Настройки → «Вкладки и память» → «Режим»: «Экономия
  памяти» (вкладки засыпают через 5 минут, выгружаются через 30, новая
  вкладка заранее не готовится), «Баланс» (10 минут и 2 часа — как было по
  умолчанию) и «Скорость» (30 минут и 8 часов). Режим — набор тех же
  настроек, что ниже на странице; изменить их можно и по одной, тогда
  режим не выбран («свои значения»). Что каждая настройка даёт, измерено —
  `docs/PERFORMANCE.md`, «Режимы памяти».

## 0.1.54

<!-- highlight-ru: Памяти мало — давние фоновые вкладки уступают её -->
<!-- highlight-en: Short of memory, old background tabs give it back -->

- **Когда памяти мало, фоновые вкладки её возвращают.** Сон сам память не
  освобождает: по документации WebView2 Windows забирает память
  приостановленной страницы, только когда её не хватает, а выгрузка
  возвращает её сразу. Теперь браузер каждые 10 секунд смотрит, сколько
  памяти свободно у системы, и, если её мало (свободно меньше двадцатой
  части, но не меньше 400 МБ и не больше 1 ГБ, или столько же осталось до
  предела выделения памяти), не ждёт таймеров: фоновые вкладки, оставленные
  больше двух минут назад, засыпают, а через 30 секунд сна выгружаются по
  одной — сначала оставленная давнее всех, — пока памяти снова не станет
  достаточно. Вкладки, которые таймеры не трогают, не трогает и это:
  открытая, со звуком, звонком или загрузкой, закреплённая; страница с
  набранным и не отправленным текстом засыпает, но не выгружается.
  Выключенные в настройках сон и выгрузка остаются выключенными.
- На странице «Производительность» — сколько памяти свободно у системы,
  предупреждение, пока её мало, и сколько вкладок выгружено из-за
  нехватки.
- **Выключение Windows больше не принимается за сбой.** Когда Windows
  завершала сеанс (выключение, перезагрузка, выход из учётной записи) или
  установщик обновления закрывал браузер, процесс заканчивался, не успев
  отметить сеанс как завершённый штатно. Следующий запуск принимал это за
  сбой: предлагал отправить отчёт об ошибке (с 0.1.53) и восстановить
  вкладки, а то, что ещё ждало записи в базу в последние мгновения, могло
  не записаться. Теперь браузер в этот момент закрывается как обычно; это
  проверяется в CI на собранном браузере.

## 0.1.53

<!-- highlight-ru: Отчёт об ошибке — одной кнопкой после сбоя -->
<!-- highlight-en: An error report in one click after a crash -->

- **Отчёты об ошибках.** Если браузер в прошлый раз завершился неожиданно,
  при запуске он предлагает отправить разработчикам отчёт: панель с кнопкой
  «Посмотреть отчёт» и галочкой «Больше не спрашивать». Отчёт можно
  отправить и самому: Настройки → «О браузере Velocity» → «Отчёты об
  ошибках»; там же вопрос после сбоя включается обратно. В отчёте — версия,
  система, версия WebView2, сообщение о сбое и последние предупреждения и
  ошибки из журнала; адреса сайтов, имена узлов, IP-адреса, почта и имя
  пользователя в путях из него вычищаются, и весь текст показывается до
  отправки — можно добавить пару слов о том, что делали, или отказаться.
  Отчёт становится задачей (issue) в репозитории проекта на GitHub. Токена
  GitHub в браузере нет: отчёт уходит посреднику (`tools/report-relay`,
  Cloudflare Workers), который проверяет его и создаёт задачу; пока
  посредник не настроен, браузер открывает форму новой задачи на GitHub,
  заполненную отчётом. Запрос идёт тем же путём, что и обычные вкладки, —
  через прокси и никогда в обход обязательного. Как настроить посредника —
  в `docs/CRASH_REPORTS.md`.

## 0.1.52

<!-- highlight-ru: WebRTC больше не раскрывает настоящий адрес мимо прокси -->
<!-- highlight-en: WebRTC no longer reveals your real address around the proxy -->

- **WebRTC больше не раскрывает настоящий адрес в обход прокси.** Защита
  WebRTC при обязательном прокси и во вкладках, привязанных к прокси,
  держалась на ключе запуска движка `--force-webrtc-ip-handling-policy=
  disable_non_proxied_udp`, а WebView2 этот ключ не учитывает: новый шаг
  самотеста показал, что звонок WebRTC во вкладке с прокси собирал
  UDP-кандидата и отправлял запросы STUN напрямую, мимо прокси, — так
  STUN-сервер сайта узнал бы настоящий адрес. Теперь в каждом документе
  таких вкладок работает защита самого браузера: звонку оставляются только
  TURN-серверы через TCP или TLS, до которых движок доходит через прокси, и
  только кандидаты-ретрансляторы — без STUN, без UDP, без адресов
  компьютера. Звонок через TURN-сервер работает; звонок без такого сервера
  не соединяется, а не идёт мимо прокси. Проверено в Chromium (тот же звонок
  без защиты доходит до подставного STUN-сервера на этом компьютере, с
  защитой — нет) и шагом самотеста на настоящем WebView2, в том числе для
  звонка, созданного из нового пустого фрейма.
- **Обязательный прокси: имена серверов WebRTC больше не уходят в DNS в
  обход прокси.** Новый шаг самотеста читает собственный журнал сетевой
  активности движка (net-log) во вкладке, привязанной к прокси, и нашёл
  утечку: страница, начинающая звонок WebRTC, заставляла движок самому
  отправлять DNS-запросы с именами своих STUN- и TURN-серверов — мимо
  прокси, хотя сам звонок шёл через прокси. Это раскрывало сети, каким
  сервисом звонков пользуются. Теперь в строгом режиме (обязательный прокси
  и WebRTC только через прокси) движок не разрешает имён сам вообще: все
  его запросы и так идут через шлюз, который передаёт имена прокси. Звонки
  через прокси от этого не ломаются — TURN-сервер достигается через прокси
  по имени, что видно в том же журнале. Подсказки `dns-prefetch` и
  `preconnect`, картинки и WebSocket утечек не дали (запросы к локальному
  кэшу имён движка, не покидающие компьютер, журнал показывает отдельно).
  Ещё один новый шаг проверяет, что WebRTC во вкладке с прокси не
  отправляет UDP в обход прокси: тот же звонок в обычной вкладке доходит до
  подставного STUN-сервера на этом компьютере, а во вкладке с прокси — нет.
- **Раздел «Графика» на странице «Производительность».** Страница
  `velocity://performance` показывает видеоадаптеры, которые перечисляет
  Windows: название, производителя, собственную видеопамять (у встроенных
  адаптеров — общую), какой из них основной и какой программный (рисует
  процессор, как у виртуальных машин без драйвера видеокарты). Рядом —
  включено ли аппаратное ускорение у работающего движка, а если настройку
  переключили — что изменится после перезапуска; сколько памяти занимает
  графический процесс движка и сколько раз он падал за сеанс. Выбрать
  адаптер WebView2 не позволяет — движок рисует на том, что назначила
  Windows («Параметры» → «Система» → «Дисплей» → «Графика»), поэтому
  страница не утверждает, какой адаптер используется, а только показывает,
  что есть и какой основной. Проверено модульными тестами (производитель по
  коду PCI, выбор основного адаптера) и тестами интерфейса на английском и
  русском, а новый шаг самотеста читает те же сведения на настоящей Windows
  в CI. Он же показал, что виртуальная машина без драйвера видеокарты
  перечисляет программный адаптер Microsoft Basic Render Driver дважды, и
  первый раз — без признака программного; теперь он всегда показывается
  программным, а не основным видеоадаптером.
- **Вкладка считается уснувшей, только если движок её приостановил.**
  Браузер помечал фоновую вкладку уснувшей и снижал ей потребление памяти,
  как только просил движок приостановить страницу; ответ движка, который
  может и отказать, не учитывался. Теперь вкладка засыпает по ответу:
  приостановленной странице снижается потребление памяти, а страница,
  которую движок приостановить не стал, остаётся работающей вкладкой, и
  браузер попросит снова при следующем обходе вкладок. Счётчик уснувших
  вкладок на странице «Производительность» считает только приостановленные
  движком, а замер 20 вкладок в самотесте пишет, сколько из них движок
  приостановил и сколько отказался.

## 0.1.51

<!-- highlight-ru: Набранный текст в фоновых вкладках больше не пропадает -->
<!-- highlight-en: Text typed in background tabs is no longer lost -->

- **Замер памяти с двадцатью вкладками на настоящем WebView2.** Новый шаг
  самотеста `many_tabs_memory` открывает 20 фоновых вкладок с обычными
  страницами и записывает в отчёт CI, сколько памяти занимают процессы
  движка с ними загруженными, уснувшими и выгруженными, сколько это на одну
  вкладку, сколько процессов отрисовки работает и за сколько выгруженная
  вкладка возвращается со своей страницей. Шаг проваливается, если выгрузка
  не завершает процессы отрисовки вкладок, — ради этого она и нужна. Цифры —
  в `docs/PERFORMANCE.md`.
- **Подпись кода — готова к включению.** Сборка умеет подписывать
  `velocity.exe`, деинсталлятор и установщик сертификатом подписи кода
  (Authenticode, SHA-256, с меткой времени) — через Azure Artifact Signing
  (сертификат Microsoft, ключ не покидает её аппаратного модуля) или файлом
  `.pfx`. Подпись включается сама, как только в репозитории добавлены
  секреты сертификата; проверяется, что подписи действительны, в том числе у
  установленных файлов, а описание выпуска называет издателя. Сам
  сертификат выдаёт удостоверяющий центр владельцу проекта после проверки
  личности — варианты, цены и шаги описаны в `docs/CODE_SIGNING.md`, там же —
  почему антивирусы могут настораживаться и как сообщить о ложном
  срабатывании. Пока сертификата нет, CI проверяет скрипт подписи и
  подписание установщика одноразовым самоподписанным сертификатом на копиях
  файлов, которые не публикуются; выпуски остаются неподписанными, и их
  описание говорит об этом.
- **Перевод во вкладке с собственным прокси идёт через этот прокси.** Текст
  страницы, который при нажатии «Перевести» браузер отправляет переводчику,
  уходил по маршруту обычных вкладок, а не вкладки, которую переводят: у
  вкладки, привязанной к прокси, при основном режиме «Напрямую» текст
  страницы уходил с настоящего адреса — хотя такая вкладка «никогда не идёт
  напрямую». Теперь запросы переводчику идут по маршруту самой вкладки: через
  её прокси, а если он отключён или удалён — не отправляются вовсе (перевод
  сообщает, что не удался). Проверено тестом с подставным прокси, в котором
  основной маршрут — прямой. Описание перевода в `docs/SECURITY.md`
  исправлено: оно рассказывало о прежнем способе (через `translate.goog`), а
  не о том, как перевод работает сейчас.
- **Загрузки приватного окна не видны в обычном.** Список загрузок и окно
  загрузок на панели показывали все загрузки сразу — пока было открыто
  приватное окно, в обычном были видны файлы, скачанные в приватном, а
  индикатор загрузок на панели обычного окна показывал их прогресс. Теперь
  каждое окно показывает и считает загрузки своего вида, как в других
  браузерах. «Повторить» для загрузки из приватного окна работает только из
  приватного окна.
- **После аварийного завершения в папке загрузок не остаётся мусора.** Если
  браузер закрылся посреди загрузки (сбой, отключение питания), запись о ней
  и раньше сохранялась («Прервано: браузер был закрыт»), но в папке
  оставались пустой файл с её именем — браузер заранее занимает имя — и
  незавершённый файл движка `.crdownload`, продолжить который нельзя. Теперь
  при следующем запуске они удаляются (в фоне, запуск их не ждёт); файл с
  данными под именем загрузки не трогается никогда.
- **«Повторить» загрузку из вкладки с собственным прокси идёт через этот
  прокси.** Раньше повтор открывал адрес в обычной вкладке — по основному
  маршруту, возможно напрямую. Теперь браузер запоминает, в каком сетевом
  контексте сделана загрузка (миграция базы 13), и повторяет её в новой
  вкладке того же контекста — через тот же прокси или никак.
- **Набранный текст в фоновой вкладке больше не пропадает.** Фоновая вкладка
  засыпает через 15 минут и выгружается из памяти через 2 часа (по
  умолчанию), и раньше черновик комментария, письма или формы, оставленный в
  ней, при следующем открытии вкладки исчезал: страница загружалась заново.
  Теперь, прежде чем усыпить вкладку (или выгрузить внутреннюю страницу
  браузера), Velocity спрашивает страницу, есть ли в ней набранный и не
  отправленный текст: поле или текстовая область, которые изменил сам
  пользователь (а не скрипт сайта), редактор, в котором стоит курсор,
  документ в режиме редактирования, страница, которая предупреждает перед
  уходом, — в том числе во фреймах того же сайта и внутри веб-компонентов.
  Такая вкладка засыпает как обычно — сон сохраняет страницу целиком, — но по
  таймеру больше не выгружается; страница, которая не ответила за 20 секунд,
  считается содержащей ввод. Пароли и строки поиска вводом не считаются.
  Когда вкладку открывают снова, ответ забывается и при следующем уходе в фон
  страница спрашивается заново. Проверено тестом интерфейса, который
  выполняет тот же сценарий в Chromium с настоящим вводом с клавиатуры (в том
  числе в поле, которое фреймворк страницы, как React, держит в согласии с
  введённым), и новым шагом самотеста на настоящем WebView2. Что не
  распознаётся — в `docs/LIMITATIONS.md`.
- **Загрузка, прерванная сетью, больше не выдаётся за паузу.** Если связь
  пропадала посреди загрузки, а движок мог её продолжить, список загрузок и
  окно загрузок на панели писали «Приостановлено» — как будто паузу нажал
  пользователь. Теперь такая загрузка показывается красным: «Прервано: сбой
  сети · 1,5 ГБ из 5,78 ГБ» (или другая причина, названная движком), с
  кнопками «Продолжить» и «Отмена»; после продолжения причина исчезает.
  Пауза, поставленная пользователем, по-прежнему называется паузой. Страница
  загрузок теперь берёт строку состояния из той же функции, что и окно на
  панели (раньше у неё была своя копия), поэтому только что начатая загрузка
  и там пишет «Начинается…», а не «0 Б из …».

## 0.1.50

Доработка выпуска 0.1.49: прокси и VPN, которые можно отключить без удаления,
понятные состояния подключений и умная замена при удалении.

- **Прокси и VPN можно отключить, не удаляя.** Кнопка питания в строке
  прокси (и «Включить»/«Отключить» для выделенных). Отключённый прокси
  остаётся в списке со своими правилами и историей проверок, но не
  пропускает трафик: сайты его правил и вкладки, привязанные к нему,
  блокируются, а не открываются напрямую; ротация и резервирование его
  пропускают. Перед отключением прокси, которым пользуются правила, браузер
  говорит, какие сайты перестанут открываться; прокси, через который идут все
  сайты, отключить нельзя — сначала выбирается другое подключение. Выбор
  отключённого прокси кнопкой «Использовать» снова включает его.
- **Четыре разных состояния вместо одного «не работает».** В правилах, в
  быстром переключателе и в диалоге удаления различаются: «Удалён»,
  «Отключён» (вами), «Временно недоступен» (браузер сам перепроверяет его) и
  «Не прошёл проверку: причина». Временно недоступный прокси никогда не
  удаляется автоматически. Панель адреса и всплывающее окно прокси называют
  отключённый прокси правила по имени.
- **Умная замена при удалении используемого прокси.** Диалог показывает
  доступные альтернативы — прокси и VPN-ключи отдельными группами — с типом,
  состоянием, результатом последней проверки и задержкой; рабочая с самой
  низкой задержкой предлагается первой с пометкой «рекомендуется» (неработающая
  не предлагается никогда). Замену можно назначить всем правилам или каждому
  своё, перевести правила на прямое соединение только явным выбором или
  выключить их. Если удаляется прокси, через который идут все сайты, в том же
  диалоге выбирается новое основное подключение, и оно применяется до удаления
  — без момента, когда подключения нет. После удаления сообщение говорит, что
  стало с правилами.
- **Быстрое переключение прокси в правилах.** Нажатие на назначенный прокси в
  «Правилах для сайтов» открывает список всех прокси и VPN с их состоянием и
  задержкой, «Напрямую» и «Изменить правило…»; правило, чей прокси был удалён,
  включается снова выбором нового. В редакторе правила список прокси
  упорядочен по работоспособности.
- Экспорт правил в PAC отказывает (а не открывает напрямую) сайтам правил,
  чей прокси отключён.
- **Контекстное меню ссылок — как в привычных браузерах.** Порядок пунктов:
  «Открыть ссылку», «Открыть ссылку в новой вкладке», «Открыть в новом окне»,
  «Открыть ссылку в приватном окне», «Открыть ссылку через прокси»;
  «Копировать текст ссылки» стоит сразу под «Копировать адрес ссылки».
  Из приватного окна «Открыть в новом окне» открывает приватное окно (раньше
  — обычное, и ссылка уходила из приватного просмотра), а во вкладке,
  привязанной к прокси, новое окно не предлагается — как и приватное, оно
  открылось бы мимо прокси вкладки.
- **Ссылки на страницах браузера (история, закладки) — настоящие ссылки.**
  Раньше у них был адрес `#`, поэтому правый клик не предлагал действий со
  ссылкой, а «Копировать адрес ссылки» копировал служебный адрес страницы.
  Теперь меню работает как на любом сайте, а ссылку можно перетащить; адреса
  не из интернета (`javascript:` закладки) ссылкой по-прежнему не становятся.
- **Собственные контекстные меню у строк прокси и правил.** Правый клик (или
  клавиша меню / `Shift+F10`) по прокси: «Использовать», «Проверить»,
  «Включить/Отключить», избранное, «Изменить», «Копировать адрес»,
  «Удалить»; по правилу: «Сменить прокси или маршрут…», «Выключить/Включить
  правило», порядок, «Изменить», «Удалить». Над полями ввода, ссылками и
  выделенным текстом остаётся стандартное меню движка (вырезать, копировать,
  вставить).
- **Новый логотип.** Буква V с «дорогой» света — в значке программы, окна,
  панели задач и трея, в установщике, на стартовой странице, в мастере
  настройки, в «О браузере» и в заголовках страниц браузера (вместо значка
  молнии), на сайте и в README. Файлы — `assets/icons/velocity.ico` (16–256
  пикселей), `velocity.png`, `velocity-1024.png` и `ui/img/logo.png`, с
  прозрачным фоном. Кнопка «Добавить сайт» на стартовой странице больше не
  рисуется серым прямоугольником.
- **Сайт браузера** (`site/`, публикация на GitHub Pages через
  `.github/workflows/pages.yml`): https://roskud.github.io/Browser-velocity/.
  Оформление в духе «жидкого стекла»: стеклянные панели с бликами по краю,
  которые в браузерах на Chromium ещё и преломляют то, что под ними (карта
  смещения строится под размер каждой панели), стеклянная линза, плавающая за
  курсором над заголовком, живой WebGL-фон в цветах нового логотипа со
  «световой дорогой». Раздел «Что внутри» — интерактивные плитки: можно
  переключить сервер, выкрутить громкость до 300%, выключить обязательный
  прокси, сгенерировать пароль. Кнопка GitHub со счётчиком звёзд, галерея
  скриншотов с iOS-переключателем, честный раздел о приватности, частые
  вопросы и скачивание последней версии (версия, дата, размер и прямые
  ссылки — из GitHub, с кэшем на полчаса). Язык — русский или английский —
  выбирается по языку посетителя и переключается. Без внешних шрифтов,
  библиотек и счётчиков; анимации отключаются, если система просит меньше
  движения.
- **Мастер первоначальной настройки доработан.** Вместо технического пункта
  «готовить шлюз при запуске» — настоящая настройка **«Подключаться
  автоматически при запуске браузера»**: если её выключить, браузер стартует
  без прокси, а выбранный прокси или VPN остаётся выбранным и включается
  одним кликом (она же — в «Менеджер прокси → Безопасность»). «Через прокси»
  и «Через VPN» — отдельные варианты, и предлагаются только существующие;
  если серверов ещё нет, мастер честно говорит об этом и после настройки
  открывает менеджер прокси, чтобы добавить прокси, VPN-ключ или подписку.
  У каждого варианта — пояснение, что именно произойдёт (в том числе что при
  «временном прямом подключении» сайтам виден настоящий адрес). Мастер
  закрывается во всех открытых вкладках, как только завершён в одной, держит
  фокус клавиатуры внутри себя и сообщает, если часть настроек начнёт
  действовать после перезапуска. Уведомления о проблемах с прокси можно
  выключить и позже («Настройки → Конфиденциальность → Сеть»); предупреждение о
  переходе на прямое подключение показывается всегда.
- **VPN-подписки обновляются сами.** Ключи, добавленные по ссылке подписки,
  теперь остаются связаны с ней: при каждом запуске браузера и затем так
  часто, как просит панель (`profile-update-interval`, по умолчанию раз в
  час), браузер загружает свежий список и обновляет ключи **на месте** —
  правила, избранное и отключение сохраняются, удалять и добавлять ключи
  заново больше не нужно. Новые серверы добавляются; пропавший из списка ключ
  не удаляется молча, а помечается «Нет в подписке» с предложением удалить;
  ключ, удалённый вами, не возвращается. Ответ без пригодных ключей ничего не
  меняет. Над списком прокси — карточка каждой подписки: название, сколько
  осталось до окончания и трафика (из `subscription-userinfo`), когда
  обновлялась, ошибка последнего обновления, кнопка «Обновить», включение
  автообновления, удаление (с ключами или без). Под каждым ключом подписки
  мелким шрифтом — «Осталось 2 дн. 5 ч (до 05.12.2026) · 259 МБ из ∞»
  (жёлтым меньше трёх дней, красным меньше суток и после окончания); срок
  виден и в окне прокси на панели инструментов. Адрес подписки (в нём токен)
  хранится только зашифрованным DPAPI и в интерфейс не передаётся.
- **Стартовая страница — только ваши сайты.** Команды автоматических плиток
  из истории убраны из браузера целиком, так что ни один сайт не появится на
  странице сам и удалённый не вернётся. Ярлыки — настоящие ссылки (адрес
  виден при наведении, их можно перетащить на вкладки), их меню по правому
  клику или клавише меню: «Открыть», «Открыть в новой вкладке», «Открыть в
  новом окне», «Копировать адрес», «Изменить», «Удалить». После удаления
  можно нажать «Отменить» — ярлык вернётся на своё место. Порядок меняется
  перетаскиванием или `Alt+←/→`. Ошибка в адресе показывается прямо в окне
  добавления, которое остаётся открытым. Значок давно открытого сайта берётся
  из сохранённых, а не только из 400 последних в памяти; у сайта без значка —
  буква на собственном цвете. На широком окне — до шести ярлыков в ряд.
  Изменения ярлыков сразу видны на всех открытых стартовых страницах.
- «Вставить и перейти» в меню адресной строки получило разрешение на чтение
  буфера обмена (только для собственного интерфейса браузера), а подсказка
  `Ctrl+Shift+L`, у которой не было глобального сочетания, убрана из меню.

## 0.1.49

Первоначальная настройка, контекстные меню, безопасное управление прокси и ручная стартовая страница:

- **Мастер первоначальной настройки (Onboarding).** При первом запуске браузера
  (и повторно из «Настройки → Основные → Первоначальная настройка») открывается
  4-шаговый мастер: знакомство с возможностями прокси, VPN и правил
  маршрутизации; выбор темы оформления (тёмная, светлая или системная Windows) с
  живым предпросмотром; базовые настройки подключения, поведения при сбоях,
  готовности шлюза при запуске и уведомлений; экран проверки и сохранения.
- **Улучшенные контекстные меню.** Восстановлено системное меню редактирования
  (Вырезать, Копировать, Вставить, Выделить всё) во всех полях ввода панели и
  всплывающих окон; при правом клике по закрытой адресной строке открывается меню
  с копированием адреса, «Вставить и перейти» (`Ctrl+Shift+L`) и редактированием;
  в контекстное меню ссылок на страницах добавлены «Открыть ссылку», «Открыть в
  новом окне» и «Копировать текст ссылки».
- **Безопасное удаление прокси и правила для сайтов.** Удаление правила больше
  не затрагивает сам прокси и соседние правила, а удаление прокси не стирает
  связанные правила: вместо этого диалог удаления предлагает выбрать другой прокси
  (единый или свой для каждого правила) с отображением типа, статуса проверки и
  задержки, либо явный перевод на «Напрямую» / отключение. В списке «Правила для
  сайтов» отображаются тип прокси, индикатор состояния и задержка, а удаление
  правила защищено подтверждением.
- **Обновлённая стартовая страница.** Автоматические плитки истории полностью
  убраны. Пользователь может добавлять неограниченное число своих ярлыков через
  круглую кнопку `+` (название и URL); ярлыки хранятся независимо от истории
  посещений, не возвращаются после удаления и имеют собственное контекстное меню
  (Открыть, Открыть в новой вкладке, Редактировать, Удалить).
- **Миграция cookies (`v10`/`v20`) и расширение-помощник.** Уточнена статистика
  переноса cookies (процентные/количественные причины пропусков: дубликаты,
  просроченные, partitioned, malformed, App-Bound `v20`), добавлены вставка
  экспорта буфером и мини-расширение для Chrome/Edge в
  `tools/cookie-helper-extension`, а при записи в WebView2 сохраняются `Path`,
  `Expires`, `SameSite` и выполняется дедупликация с существующими cookies.

## 0.1.48

Объединение веток и доработки стабильности:

- **Включён PR #14 (`0.1.46`):** индексированные подсказки адресной строки и
  плитки новой вкладки для большой истории, запись `PANIC` в `velocity.log`
  перед аварийным завершением релизной сборки и устойчивый самотест
  блокировки трекеров.
- **Возврат из трея и завершение сеанса Windows:** при восстановлении окна
  из области уведомлений принудительно планируется повторная перерисовка
  движка (без риска чёрного кадра), а при завершении работы Windows
  (`WM_ENDSESSION`) браузер сохраняет сессию как корректный выход.

## 0.1.47

Работа в фоне:

- **Сворачивание в трей.** Закрытие последнего окна больше не завершает
  браузер: окно прячется, а Velocity остаётся в области уведомлений
  (трее) рядом с часами. Вкладки, загрузки и прокси/VPN продолжают
  работать. Щелчок по значку возвращает окно (если в нём не осталось
  вкладок, открывается новая). Правый щелчок открывает меню
  «Открыть Velocity / Выйти».
- Настройка «Сворачивать в трей при закрытии» (Настройки → Внешний вид →
  Окно), включена по умолчанию. Если её выключить, закрытие последнего
  окна снова завершает браузер, а спрятанное окно сразу возвращается.
- Повторный запуск браузера, пока он в трее, возвращает окно.
- В главном меню появился пункт «Выход»: он завершает браузер полностью.
  Если идут загрузки, браузер сначала предупредит. Пункт «О браузере
  Velocity» теперь только в Настройках, чтобы меню по-прежнему
  помещалось на экране 1366×768.
- Приватное окно при закрытии по-прежнему закрывается, а не прячется:
  его данные не должны его пережить.

## 0.1.46

Оптимизация и стабильность (блок 1).

- **Подсказки адресной строки быстрее на большой истории.** Раньше на
  каждый набранный символ браузер перебирал и сортировал всю историю: на
  100 000 страниц (например, после импорта из Chrome) это 60-80 мс на
  символ. Теперь сначала просматриваются самые посещаемые страницы по
  новому индексу, и короткий запрос («a», «gi») занимает около 2 мс.
  Подсказки при этом те же самые: тест сверяет их с полным перебором.
- **Плитки новой вкладки** считаются по индексу без чтения всей таблицы
  истории: на той же базе 52 мс → около 20 мс.
- **Паника больше не исчезает бесследно.** Релизная сборка при внутренней
  ошибке завершается сразу, и раньше в журнале ничего не оставалось.
  Теперь перед выходом в `velocity.log` пишется строка `PANIC` с местом в
  коде, потоком и сообщением.
- **Самотест блокировки трекеров** больше не падает, если движок сообщает
  о втором заблокированном запросе чуть позже, чем о загрузке страницы
  (случайный сбой в CI). Если запрос к заблокированному хосту на самом
  деле дошёл до сервера, тест по-прежнему падает сразу.

## 0.1.45

Этап 2: оформление.

- **Часы и приветствие на новой вкладке:** крупное время и «Доброе утро»,
  «Добрый день», «Добрый вечер» или «Доброй ночи» над строкой поиска. Время
  меняется ровно со сменой минуты. Выключается в Настройки → Внешний вид →
  Оформление → «Часы и приветствие на новой вкладке»; тогда снова виден
  логотип Velocity.
- **README:** описание менеджера паролей (автозаполнение, сохранение после
  входа, добавление, изменение, экспорт).
- **README:** восстановление после сбоя движка, «Повторить» для загрузок,
  подсказка надёжного пароля, порядок и история проверок прокси.

## 0.1.44

Стабильность (продолжение исправления чёрного экрана из 0.1.40):

- **Сворачивание в панель задач.** Пока окно свёрнуто, страницы и панель
  вкладок скрываются, как этого требует движок WebView2, и показываются
  снова, когда окно разворачивают. Раньше они оставались «видимыми» в
  свёрнутом окне и после разворачивания могли показываться чёрными. Заодно
  свёрнутый браузер меньше нагружает компьютер.
- После разворачивания окна и после сбоя графического процесса движка
  страница, панель вкладок и открытое меню через полторы секунды
  перерисовываются ещё раз — первая перерисовка могла случиться раньше,
  чем движок был готов рисовать.
- Самопроверка в CI сворачивает и разворачивает окно и проверяет, что всё
  снова на экране.

## 0.1.43

Доработка функций: в браузере были команды без кнопок в интерфейсе.

- **Порядок закладок.** На странице «Закладки» закладку или папку можно
  перетащить выше или ниже другой либо в папку (на середину строки папки
  или на папку в строке пути над списком). С клавиатуры: Alt+↑ и Alt+↓
  перемещают выбранную строку. Корневые папки и результаты поиска не
  перетаскиваются.
- **Порядок прокси.** В менеджере прокси строки перетаскиваются так же,
  или Alt+↑/↓. Избранные остаются вверху: строка перемещается среди строк
  своего вида. При включённом поиске или фильтре порядок не меняется.
- **История проверок прокси.** Нажатие на результат проверки или на
  надёжность прокси открывает последние 50 проверок: время, результат
  или причина сбоя, задержка, внешний IP и страна, а сверху — доля
  успешных и средняя задержка. Браузер хранил эту историю и раньше, но
  показать её было нельзя.

## 0.1.42

Доработка функций: надёжный пароль при регистрации.

- Когда вы ставите курсор в поле нового пароля (форма регистрации или смены
  пароля), над страницей появляется панель «Придумать надёжный пароль для
  …?». Кнопка «Вставить надёжный пароль» вставляет случайный пароль из 18
  символов (строчные и прописные буквы, цифры, символы `-_.!?`; без
  похожих 0/O и 1/l/I) сразу в поле пароля и в поле повтора. После
  регистрации браузер, как обычно, предлагает этот пароль сохранить.
- Пароль берётся из системного генератора случайных чисел и нигде не
  хранится, пока вы его не сохраните.
- Переключатель «Предлагать надёжный пароль при регистрации» — в
  «Настройки → Конфиденциальность → Формы».

## 0.1.41

Поиск и исправление ошибок (этап 2, блок 1):

- **«Повторить» для загрузок.** У загрузки, которая прервалась (сеть,
  сервер, закрытый браузер) или была отменена, на странице загрузок и во
  всплывающем меню загрузок появилась кнопка «Повторить». Загрузка
  начинается заново с того же адреса, старая строка заменяется новой.
  Для адресов `blob:` и `data:` кнопки нет: такие данные исчезают вместе
  со страницей.
- **Громкость вкладки:** слежение за новыми видео и аудио на странице
  срабатывает не чаще нескольких раз в секунду, а не после каждого
  изменения страницы (лишняя нагрузка на лентах и чатах при громкости
  не 100 %).
- **Вёрстка в узком окне:** в настройках подпись больше не наезжает на
  выпадающий список: если обоим не хватает места, список переходит на
  строку ниже. Переключатели (например, режим прокси) переносятся на
  вторую строку, а не вылезают за край карточки. В менеджере прокси при
  ширине окна 760–980 px колонка с именем больше не сжимается до пары
  букв, а длинный значок («Используется») обрезается многоточием.

## 0.1.40

Стабильность:

- **Браузер больше не остаётся чёрным после сбоя движка.** Если
  процесс движка WebView2 неожиданно завершался (сбой, видеодрайвер,
  нехватка памяти, антивирус), вместе с ним пропадали панель вкладок,
  меню и все страницы, а окно оставалось чёрным до перезапуска — даже
  «Обновить» не помогало, потому что браузер продолжал обращаться к уже
  мёртвому движку. Теперь движок запускается заново сам: панель
  вкладок и адресная строка появляются снова, открытая вкладка
  загружается заново, остальные — когда на них переключитесь. Сверху
  появляется сообщение о том, что произошло.
- Если движок падает несколько раз подряд (больше трёх раз за две
  минуты), страницы больше не перезагружаются сами, чтобы не попасть в
  цикл, а браузер предлагает перезапуститься и подсказывает выключить
  аппаратное ускорение.
- Сбой процесса, который рисует панель вкладок или меню, тоже больше не
  оставляет их пустыми: панель загружается заново, меню создаётся заново.
- После сбоя графического процесса движка заново перерисовываются не
  только страница, но и панель вкладок и открытое меню — раньше на них
  могли оставаться чёрные области.
- Самопроверка в CI теперь принудительно завершает процесс движка и
  проверяет, что окно восстанавливается само.

## 0.1.39

Доработка функций: менеджер паролей.

- **Добавить пароль вручную.** В «Настройки → Конфиденциальность →
  Сохранённые пароли» есть кнопка «Добавить»: сайт (можно без `https://`),
  логин и пароль. Если для этого сайта и логина пароль уже есть, браузер
  скажет об этом и окно останется открытым.
- **Изменить пароль.** У каждой записи есть кнопка «Изменить»: можно
  поправить сайт, логин и пароль. Пустое поле пароля оставляет прежний
  пароль.
- **Экспорт в CSV.** Кнопка «Экспорт в CSV» записывает все пароли в папку
  загрузок, в формате Chrome и Edge (`name,url,username,password`), который
  читают все браузеры и импорт самого Velocity. Перед записью браузер
  предупреждает, что пароли будут в файле открытым текстом. Существующий
  файл не перезаписывается. Пароли, которые не читаются на этом
  компьютере, в файл не попадают, и браузер сообщает, сколько их.

## 0.1.38

Доработка функций: пароли теперь работают на сайтах, а не только в списке
настроек.

- **Автозаполнение паролей.** На странице входа сайта, для которого есть
  сохранённые пароли, над страницей появляется панель «Сохранённый пароль
  для …. Войти как:» с кнопками логинов. Логин и пароль вводятся в форму
  только после нажатия на кнопку и только если на вкладке всё ещё тот же
  сайт. Поддерживаются обычные формы и формы, которые сайт рисует сам
  (React и подобные), с вариантами адреса сайта `www.` и переходом с http
  на https. «Не предлагать здесь» скрывает панель для этого сайта до
  закрытия окна.
- **Сохранение пароля после входа.** Когда вы входите на сайт, браузер
  предлагает сохранить пароль или обновить уже сохранённый, если он
  изменился. «Никогда для этого сайта» запоминается; список таких сайтов
  есть в настройках, и любой из них можно убрать. В приватных окнах
  сохранение не предлагается. Панель остаётся после перехода на страницу,
  куда сайт отправил вас после входа.
- **Настройки → Конфиденциальность → Формы:** отдельные переключатели
  «Предлагать сохранённые пароли на страницах входа» и «Предлагать
  сохранить пароль после входа». Прежний переключатель теперь честно
  назван «Сохранение паролей самим движком WebView2»: он включает
  отдельное хранилище движка Edge, а не список Velocity.
- Безопасность: сайты по-прежнему не могут обращаться к браузеру. Принимаются
  только два сообщения встроенного скрипта страницы, а сайт, о котором идёт
  речь, браузер берёт из адреса документа, а не из сообщения. Поэтому
  страница может предложить сохранить пароль только для себя самой.

## 0.1.37
Этап 2: оформление. Новая группа «Оформление» в Настройки → Внешний вид;
каждый параметр меняет вид сразу во всех окнах, меню и страницах:

- **Размер текста интерфейса:** мелкий, обычный, крупный. Касается вкладок,
  меню и страниц браузера; масштаб сайтов не меняется.
- **Скругление углов:** строгие, обычные, круглые: вкладки, поля, меню,
  карточки.
- **Цветная панель вкладок:** полоса вкладок и панель инструментов
  окрашиваются в цвет акцента (как colorways в Firefox). По умолчанию
  выключено.
- **Кнопка закрытия на вкладках:** только на активной и под курсором или
  на всех вкладках.
- **Значки в меню:** можно скрыть, как в Firefox; галочка у отмечаемых
  пунктов переезжает в конец строки.
- **Тонкие полосы прокрутки** на страницах браузера и в меню: под
  курсором полоса становится шире. Можно вернуть прежние.
- **Фон новой вкладки:** без фона, «Сияние» (мягкий свет цвета акцента,
  по умолчанию) или «Северное сияние» (медленно движется; стоит на месте,
  если анимации выключены или Windows просит меньше движения).
- **Сбросить оформление:** одна кнопка возвращает все эффекты и параметры
  оформления к исходным; тема и акцент остаются.

## 0.1.36

Этап 2: современный интерфейс. У каждого нового эффекта свой
переключатель (Настройки → Внешний вид → Кастомизация):

- **Анимация вкладок:** новая вкладка плавно раскрывается, а полоска
  выбранной вкладки появляется из середины.
- **Анимация меню и панелей:** меню, подсказки адресной строки и
  всплывающие панели появляются плавно.
- **Анимация страниц браузера:** настройки, история, загрузки и другие
  страницы появляются плавно, карточки приподнимаются под курсором.
- Все три эффекта подчиняются общему переключателю «Плавные анимации
  интерфейса»: если он выключен, они тоже выключены. Теперь он действует
  и на страницах браузера (раньше только на полосе вкладок и в меню).
  Системная настройка Windows «Показывать анимацию» по-прежнему
  соблюдается.
- **Плавающие вкладки в стиле Firefox:** вкладки-пилюли стоят по центру
  полосы, между ними есть промежуток, разделителей нет. Кнопка «+»
  выровнена по вкладкам.
- Вкладка под курсором подсвечивается мягче выбранной. Раньше в светлой
  теме она выглядела ярче активной.

Исправления:

- **Громкость вкладки:** уровень, выставленный перетаскиванием,
  сохраняется, даже если меню закрыли сразу. Громкость меняется во время
  перетаскивания, а не только после него.
- **«Спрашивать, куда сохранять»:** если загрузок несколько, окна
  «Сохранить как» открываются по очереди, а не все сразу.
- **Полоса вкладок:** если новая вкладка не помещается, после её появления
  включается прокрутка вкладок, и новая вкладка видна целиком.
- **VPN через CDN:** у ключей `vless://` с WebSocket, HTTPUpgrade или XHTTP
  без `sni`, но с `host`, сертификат проверяется по имени из `host`, как
  в v2rayN и v2rayNG. Раньше проверялся адрес сервера (обычно это IP
  CDN), и подключение не проходило.

## 0.1.35

Доработка блоков 3, 6 и 8:

- **«Спрашивать, куда сохранять» теперь работает.** Настройка была в
  интерфейсе, но загрузка её не учитывала. Теперь перед загрузкой
  открывается системное окно «Сохранить как» с именем файла и папкой
  загрузок. Отмена в окне отменяет загрузку. Если окно не удалось
  открыть, файл сохраняется в папку загрузок, как обычно.
- **Избранные прокси в быстром меню:** показываются все избранные (раньше
  не больше 12 вместе с остальными), затем остальные до 12 строк. Прокси,
  который сейчас используется, виден всегда, даже если он дальше в списке.
- **Громкость вкладки:** ограничитель (лимитер) включается только при
  усилении выше 100 %. При 100 % и ниже звук идёт как задумано страницей,
  без сжатия динамики. Смена уровня теперь плавная, без щелчков
  в динамиках.

## 0.1.34

Перенос данных из других браузеров (блок 4):

- **Браузер открыт — файлы заняты:** если Edge, Chrome или другой
  источник держит файлы истории, закладок или cookies, в окне переноса
  появляется кнопка «Закрыть браузер и повторить». Velocity закрывает
  только процессы, которые держат эти файлы (Windows Restart Manager),
  и сразу запускает перенос заново. Если закрыть не удалось, показывается
  понятная причина.
- **Прогресс по этапам:** во время переноса кнопка показывает, что сейчас
  делается: закладки, история, cookies, вкладки, запись, вход на сайты.
- Шифрование cookies Chrome/Edge (App-Bound, v20) по-прежнему нельзя
  снять законно; для них остаётся импорт файла JSON или cookies.txt.

## 0.1.33

VPN-подписки: все форматы панелей и новые транспорты VLESS (доработка
0.1.28 и 0.1.31):

- **WebSocket и HTTPUpgrade:** ключи `vless://` с `type=ws` и
  `type=httpupgrade` (часто через CDN) теперь подключаются, а не
  отклоняются. В тестовой подписке это 18 серверов.
- **REALITY без `sni`:** если в ссылке не указан `sni`, берётся домен
  сервера, как это делает Xray. Ссылки с IP-адресом без `sni`
  по-прежнему отклоняются с понятной причиной.
- **Параметр `fm` (finalmask):** принимаются только маски, которые сервер
  не обязан понимать (`fragment`, `noise` и т. п.). Ключ с маской, которую
  должен поддерживать и сервер (`header-custom`, `sudoku`, `salamander`),
  отклоняется сразу: иначе он добавился бы, но никогда бы не подключился.
- **Clash YAML и Xray JSON с адресами `https://`:** раньше такая подписка
  (DNS-over-HTTPS, rule-providers) читалась как обычный список и давала
  0 серверов. Теперь формат определяется по структуре.
- **Новые форматы:** массив конфигураций Xray, который Remnawave отдаёт
  Happ и Streisand (имена берутся из `remarks`), sing-box JSON и Clash
  в flow-стиле (`- {name: .., type: ..}`). Серверы VMess, Trojan и
  Shadowsocks показываются по именам как неподдерживаемые.
- **Перебор клиентов надёжнее:** повторные запросы от имени Happ, v2rayNG,
  v2rayN, Streisand, Clash Verge и sing-box делаются при любом ответе без
  серверов (HTML, заглушка, ошибка), а не только при HTML.
  `User-Agent` отправляется точно, как у клиента (раньше уходило
  `Happ/2.0/0.1.28`).
- **Название и трафик из тела подписки:** строки `#profile-title:` и
  `#subscription-userinfo:` в стиле Happ используются, если панель
  не прислала их в заголовках.

## 0.1.32

Внешние приложения и OAuth-редиректы (доработка 0.1.27):

- **Один диалог вместо двух:** после «Открыть» в баннере браузера WebView2
  больше не показывает поверх свой системный диалог. Запуск в движке
  отменяется сразу, а приложение запускает сам браузер через оболочку
  Windows (как рекомендует Microsoft для собственного диалога).
- **Нет «Соединение прервано» при долгом ответе:** раньше вкладка падала
  в ошибку, если пользователь думал над баннером дольше 5 секунд. Теперь
  навигация к схеме приложения (`opengate://`, `tg://`, `happ://` и т. п.)
  распознаётся ещё на старте, в том числе после серверного редиректа,
  и вкладка всегда остаётся на своей странице.
- **Название приложения как в Edge:** берётся из реестра Windows
  (FriendlyAppName), например «Telegram Desktop».
- **Повторные попытки сайта:** страница входа, которая повторяет запуск
  каждую секунду, обновляет один баннер, а не плодит новые. Баннер
  остаётся, даже если страница сразу перешла на «можно закрыть вкладку».
- **Приложение не установлено:** вместо страницы ошибки показывается
  подсказка «Не найдено приложение для ссылок …», а сбой запуска
  сообщается отдельно.

## 0.1.31

Исправление разбора VLESS-ключей из VPN-подписок:

- **Поддержка параметра `fm` в `vless://`:** клиентские параметры
  фрагментации и шума (`fm`, используемые в Happ и современных панелях)
  больше не отклоняют VLESS-ссылки, как и в `hysteria2://`.

## 0.1.30

Доработка настроек вкладок:

- **Подтверждение закрытия окна с несколькими вкладками:** настройка
  «Спрашивать перед закрытием нескольких вкладок» (`confirm_close_multiple`)
  теперь показывает информационный баннер с количеством открытых вкладок
  и кнопкой «Всё равно закрыть».

## 0.1.29

Кастомизация интерфейса и полировка в стиле современного Firefox:

- **Настройки кастомизации и эффектов:** в разделе «Внешний вид»
  появился блок «Кастомизация и эффекты» с отдельными переключателями
  для каждого визуального эффекта:
  - **Плавные анимации интерфейса** (`ui_animations`);
  - **Плавающие вкладки-пилюли** (`floating_tabs`);
  - **Световые акценты и глубина панелей** (`translucent_surfaces`).
- **Обновление без перезапуска:** переключение любого эффекта сразу
  применяется ко всем открытым окнам, панели и всплывающим меню.

## 0.1.28

Универсальный загрузчик VPN-подписок:

- **Совместимость с панелями (Happ, v2rayN, Clash):** если панель подписки
  отвечает HTML-заглушкой, пустым ответом или ошибкой на стандартный
  заголовок, загрузчик автоматически повторяет запрос с `User-Agent`
  клиентов `v2rayN/6.45`, `Happ/2.0` и `clash-verge/v1.7.7`.
- **Поддержка форматов Xray/Happ JSON и Clash YAML:** помимо обычных
  ссылок и Base64-подписок, менеджер прокси теперь извлекает серверы
  VLESS и Hysteria 2 из JSON-конфигураций (`outbounds`) и YAML-списков
  (`proxies:`), а лимит размера текста подписки увеличен до 4 МБ.
- **Метаданные подписки:** парсятся заголовки `profile-title` (включая
  `base64:...`) и `subscription-userinfo`, а название подписки показывается
  в уведомлении об успешной загрузке.

## 0.1.27

Внешние протоколы и OAuth-редиректы:

- **Подтверждение открытия внешних приложений:** при переходе по ссылкам
  `opengate://`, `antigravity://`, `happ://`, `tg://` и другим внешним
  URI-схемам браузер показывает сверху баннер с названием приложения из
  реестра Windows, кнопками «Открыть» / «Отмена» и галочкой «Всегда
  разрешать для этого сайта» (сохраняется отдельно для каждого сайта и схемы).
- **Нет ошибки «Соединение прервано» при редиректах:** автоматические
  редиректы авторизации (OAuth / VPN-ключи) на внешние схемы больше не
  блокируются из-за отсутствия клика и не заменяют открытую вкладку
  страницей ошибки `CONNECTION_ABORTED`.
- **Локальные OAuth-коллбэки напрямую:** адреса `localhost`, `127.0.0.1`
  и `::1` при включённом обходе локальных адресов всегда идут напрямую даже
  во вкладках, закреплённых за прокси, чтобы авторизация локальных
  приложений не сбрасывалась удалённым прокси.

## 0.1.26

Удобство, тема и загрузки:

- **Системная тема по умолчанию:** новый профиль запускается с темой
  «Как в системе» и продолжает автоматически переключаться вслед за
  оформлением Windows.
- **Прогресс загрузок больше не застревает:** финальное событие завершения
  передаёт фактический размер и переводит загрузку в `100%`, а запоздалые
  события прогресса больше не могут перезаписать завершённую или отменённую
  загрузку.
- **Избранные прокси сверху:** в менеджере прокси избранные серверы
  автоматически поднимаются в начало списка, а во всплывающем меню прокси
  вынесены в верхний блок «Избранные».
- **Плавный ползунок громкости вкладки `0%–300%`:** в контекстном меню
  вкладки появился ползунок с шагом 5%, прилипанием к `100%`, быстрым
  отключением звука (`0%`) и сбросом на `100%`, а усиление выше `100%`
  проходит через ограничитель (`DynamicsCompressorNode`) для защиты от
  клиппинга.

## 0.1.25

Перенос данных:

- **Крупные экспорты cookie до 16 МБ:** при импорте cookie из файла JSON
  (Cookies Manager Pro / Cookie-Editor) или `cookies.txt` файлы свыше 2 МБ
  автоматически разбиваются на пакеты, чтобы «Export all» с тысяч сайтов
  импортировался целиком.
- **Корректный разбор `partitionKey` из расширений MV3:** объекты с пустым
  `topLevelSite: null` больше не отбрасываются как partitioned cookie.
- **Понятная подсказка и переход к импорту cookie из файла:** при попытке
  перенести данные из Edge/Chrome с защитой `v20` в отчёте прямо появляется
  пояснение и кнопка перехода к загрузке файла cookie, а при переносе только
  открытых вкладок — ссылка «Открыть закладки».

## 0.1.24

Перенос данных:

- **Открытые вкладки браузеров Chromium.** При переносе из Chrome, Edge,
  Яндекс Браузера, Brave, Vivaldi и Opera можно забрать открытые вкладки
  последней сессии (`Sessions/Session_*` в формате SNSS) в папку закладок
  «Вкладки прошлой сессии» — в том числе пока сам браузер работает. Служебные
  адреса, ненормальные окна (popup, DevTools) и закрытые вкладки не берутся.
  Выбор только этого пункта без закладок, истории и cookie тоже работает.
- **Импорт cookie из файла.** На странице «Настройки» → «Перенос данных»
  появилась карточка импорта cookie из экспортированного файла JSON
  (Cookie-Editor) или `cookies.txt` (Netscape, включая `#HttpOnly_`) до 2 МБ
  и до 20 000 записей. Это даёт рабочий способ перенести входы на сайты из
  современных Chrome и Edge, где прямое чтение базы cookie закрыто
  шифрованием `v20` (App-Bound Encryption). Ограничения описаны в
  `docs/LIMITATIONS.md`.

VPN-ключи и прокси:

- **До 1000 ключей за раз и аккуратная работа с подписками.** Лимит
  импорта VPN-ключей поднят с 200 до 1000 с предупреждением при обрезке;
  список транспортов в диалоге упоминает gRPC и XHTTP (`stream-one`). Для
  подписок по `http://` флажок отправки идентификатора устройства скрыт и
  идентификатор не отправляется.
- **Порог отказов при проверке прокси и единый тайм-аут Hysteria 2.**
  Рабочий прокси теперь помечается недоступным только после заданного
  числа подряд идущих сбоев (`failure_threshold`), а параллельные
  подключения к недоступному серверу Hysteria 2 разделяют один общий
  тайм-аут вместо последовательного ожидания очереди.

Вкладки, приватность и доступность:

- **Скрытие топ-сайтов без удаления истории.** Кнопка удаления плитки на
  новой вкладке скрывает сайт с новой вкладки (отдельный список в базе,
  версия схемы 8), не удаляя его из истории посещений.
- **Приватные вкладки и фон.** Переходы в приватных окнах больше не попадают
  в статистику производительности и общий кеш иконок; групповое закрытие
  вкладок («Закрыть другие», «Закрыть вкладки справа») не будит выгруженные
  соседние вкладки, а заглушение звука запоминается и для выгруженных или
  упавших вкладок.
- **Доступность уведомлений.** Всплывающие уведомления интерфейса и страниц
  используют роли `status` / `alert` и `aria-live`.

## 0.1.23

VPN-ключи:

- **Транспорты VLESS: gRPC и XHTTP.** Ключи с `type=grpc` и `type=xhttp`
  (XHTTP в режиме stream-one) подключаются, в том числе под REALITY и TLS.
  Проверены против эталонного сервера Xray. Не поддерживаются XHTTP в режимах
  `packet-up` и `stream-up`; подробности — в `docs/PROXY.md`.
- **Подписки с привязкой к устройству.** Загрузка подписки передаёт идентификатор
  установки, если включён флажок «Передать идентификатор этого устройства»
  (включён по умолчанию). Если панель отказала устройству, браузер показывает
  причину отказа и текст панели, если она его прислала, и ничего не добавляет.
  Идентификатор уходит только по `https://` и только на сервер (имя хоста),
  который вы ввели: при переадресации на другой хост он не уходит, а по `http://`
  не уходит совсем.
- **Hysteria 2.** Ключи `hysteria2://` и `hy2://` (QUIC, пароль, проверка
  сертификата по корням, по отпечатку `pinSHA256` или без проверки с согласия).
  Обфускация `obfs` и переключение портов пока не поддерживаются: такие ключи
  не добавляются, с названием причины.
- **Стабильный запрос доверия к сертификату подписки.** Фоновое обновление
  предпросмотра в окне добавления VPN-ключа больше не затирает запрос отпечатка
  ненадёжного сертификата и статус загрузки подписки.

Перенос из Firefox:

- Открытые вкладки последнего сеанса Firefox переносятся папкой закладок
  «Вкладки прошлой сессии». Чтение файла сеанса защищено от слишком больших и
  повреждённых данных.

## 0.1.22

Расширения:

- **«See All Options» открывает страницу настроек вкладкой.** Раньше из меню
  расширения открывалось отдельное окно движка с ошибкой «Не удаётся открыть
  эту страницу». Теперь страница открывается во вкладке Velocity, а окно
  расширения закрывается.
- **Импорт файла в окне расширения.** Окно не закрывается, когда открывается
  системный диалог выбора файла (например, импорт в Cookie Pro).
- **Запрос ключа безопасности или passkey.** Окно расширения больше не должно
  закрываться при таком запросе. Исправление проверено не на всех ключах.

Загрузки:

- Отменённая или прерванная загрузка не оставляет пустой файл в папке
  «Загрузки». Пустой файл, созданный под имя, которое в итоге не понадобилось,
  тоже удаляется.

## 0.1.21

Интерфейс:

- **Украинский язык.** Интерфейс можно показать по-украински: выбрать в
  настройках или взять язык Windows. Перевод сделан машинно; заметные ошибки
  можно присылать в отзывы.
- **Плавное появление** при переходе между разделами настроек, при смене
  режима прокси и у отчёта об импорте паролей.

Пароли:

- **Импорт паролей из файла CSV.** Экспорт паролей из Chrome, Edge, Яндекс
  Браузера, Opera, Brave, Vivaldi или Firefox импортируется в «Настройки» →
  «Перенос данных». Пароли хранятся в профиле в зашифрованном виде: на
  Windows через DPAPI, вне Windows до конца сеанса. В списке пароль
  показывается только по нажатию. Автозаполнения нет: Velocity не подставляет
  пароли в формы и не отправляет их сайтам.
- Импорт принимает файл до 2 МБ и до 20 000 строк. Пропущенные строки отчёт
  перечисляет с номером строки и причиной; если файл длиннее, он говорит, сколько
  строк не прочитано.

Безопасность:

- После разбора файла с паролями его текст очищается из памяти там, где
  это возможно. Полностью исключить копии в памяти языка нельзя; что именно
  остаётся — в [docs/SECURITY.md](docs/SECURITY.md).
- Ошибки чтения файла, удаления и буфера обмена показываются понятным
  текстом, а не общей ошибкой.

## 0.1.20

Безопасность:

- **Список профилей для переноса данных** (окно «Перенос данных») мог
  посчитать файл другого браузера существующим, даже если на самом деле это
  была ссылка на сетевую папку — сам список открывался с такой ссылкой уже
  без запроса на перенос, а Windows подключалась бы к чужому серверу по сети.
  Теперь такая ссылка просто не учитывается, как и раньше для самих папок
  профилей.
- **Перенос данных**: саму базу истории, куки и другие файлы другого
  браузера теперь тоже проверяют на то, что это не ссылка на сетевую папку,
  причём прямо перед тем, как их открыть — не только один раз, при показе
  списка профилей, а при каждом переносе данных из уже выбранного профиля.
- **VLESS (VPN-ключи)**: ключ, которым браузер проверяет сервер REALITY на
  протяжении всего соединения, теперь стирается из памяти сразу после
  использования — раньше это делалось только для половин разового обмена
  ключами, но не для этого отдельного, более долгоживущего ключа.
- Смена прокси или правил маршрутизации больше не может на долю секунды
  принять решение по смеси старых и новых настроек прокси — такое
  несовпадение могло неверно применить (или временно не применить)
  обязательный прокси для одного-единственного соединения прямо в момент
  смены настроек.

Прокси:

- **Индикатор маршрута** мог показывать «подключено» ещё какое-то время
  после того, как единственный прокси в ротации стал недоступен, если
  браузер настроен оставаться на нём, а не переключаться сам. Теперь
  индикатор сразу показывает, что прокси не работает.
- **Импорт списка прокси**: имя пользователя SOCKS5 с двоеточием раньше
  обрезалось при экспорте в виде ссылки — теперь сохраняется полностью и
  переживает повторный импорт без потерь.
- **Импорт списка прокси в формате JSON**: одна повреждённая запись раньше
  отменяла перенос всего списка — теперь принимаются годные записи, а про
  негодные отдельно сказано, какая строка и почему не подошла.
- Экспортированный PAC-файл («свой прокси» → «Экспорт») слабее, чем
  встроенная проверка браузера, понимал, что считается локальным адресом —
  не хватало части приватных диапазонов IPv6 и адресов вида 100.64.0.0/10
  (частые у операторов мобильного интернета). Теперь совпадает один в один.

Расширения:

- **Оценка разрешений расширения** перед установкой: подстановочный адрес
  вроде `*.s3.amazonaws.com` или `*.storage.googleapis.com` раньше
  засчитывался как доступ к одному конкретному сайту, хотя на деле это
  доступ ко всем сайтам, у кого есть бакет на этом облачном хранилище.
  Добавлены эти и другие частые многопользовательские домены.

## 0.1.19

Стабильность:

- **Страница, которая перестала отвечать**, раньше просто висела: теперь,
  как в других браузерах, на вкладке появляется «Страница не отвечает» с
  кнопкой «Перезагрузить».
- **Сбой графического процесса движка** мог оставить на странице чёрные
  области до следующей перерисовки — теперь страница перерисовывается сразу,
  а если сбой повторяется, браузер предлагает выключить аппаратное ускорение
  (обычное лечение для видеодрайвера, с которым движок не ладит) и открывает
  эту настройку.
- **Звонок или музыка в фоновой вкладке больше не «усыпляются».** Вкладка,
  которая запрашивала камеру или микрофон (Meet, Discord, Zoom в браузере),
  не засыпает, пока на ней эта страница; вкладка, игравшая звук в последние
  5 минут (пауза между треками, тишина в звонке), тоже.
- **Перевод**: часть страницы, для которой переводчик не ответил из-за
  обрыва связи, запрашивается ещё раз.

Удобство:

- **«ё» и «е» в поиске — одна буква**, как в Яндексе и Google: «ежик»
  находит «Ёжик» в истории, закладках, загрузках и среди открытых вкладок.
- **Ctrl+Enter в адресной строке** превращает слово в адрес сайта:
  «youtube» → www.youtube.com, как в других браузерах.
- **Очистка всей истории** удаляет и масштаб, запомненный для сайтов, — он
  тоже выдаёт, какие сайты посещались.

## 0.1.18

Добавлено:

- **Поиск на странице с числом совпадений.** Теперь ищет сам движок: все
  совпадения подсвечиваются, в строке поиска видно «2/7», Enter и
  Shift+Enter переходят к следующему и предыдущему.
- **Масштаб запоминается для каждого сайта**, как в Chrome: увеличили сайт —
  он и дальше открывается увеличенным (в том числе после Ctrl+колесо), а
  другие его вкладки меняются сразу. Приватное окно пользуется запомненным,
  но своего не запоминает.
- **Громкость вкладки до 300 %** (меню вкладки → «Громкость») — вместо
  расширений-усилителей вроде Volume Master, которые в WebView2 не работают.
  Звук с чужого сайта без разрешения (CORS) не трогается: иначе он бы
  пропал, а не стал громче.
- **Адрес в русской раскладке**: «нщгегиу» или «пщщпду» находят в истории
  youtube и google — ниже строки «искать…».

Исправлено:

- **Сайты, которые ждут Google Analytics или Tag Manager**, больше не
  ломаются от блокировки: вместо заблокированного скрипта страница получает
  безвредную заглушку браузера — кнопка заказа, ждущая «счётчик отработал»,
  срабатывает, а страница со «скрытием до загрузки» (антимерцание)
  показывается сразу, а не через 4 секунды. Ничего не загружается и никуда
  не отправляется.

## 0.1.17

Перевод страниц, проверенный на настоящем движке:

- **Перевод страниц на месте не работал вовсе.** Каждая попытка кончалась
  сообщением «Эту страницу нельзя перевести»: WebView2 возвращает
  результат скрипта в виде JSON, и прочитанный со страницы текст приходил
  «обёрнутым» ещё раз — браузер его не узнавал. Теперь читается в обоих
  видах, а самотест на настоящем WebView2 проверяет перевод от начала до
  конца, чтобы такое больше не прошло незамеченным.
- **Переводилась только верхняя часть страницы** — первые 400 кусочков
  текста; на длинной статье или на сайте с большим меню до самого текста
  дело не доходило. Теперь до 2500 разных текстов; одинаковые (пункты
  меню, кнопки) переводятся один раз, а числа и знаки не отправляются вовсе.
- **Слова слипались вокруг ссылок и выделенного** («Привет<b>мир</b>»
  становилось «Приветмир»). Пробелы теперь сохраняются.
- **Код (`<code>`, `<pre>`) и элементы с классом `notranslate`** больше
  не переводятся.
- **Текст, появившийся после перевода, тоже переводится** — новые сообщения
  в чате, следующий экран бесконечной ленты, следующий вид одностраничного
  сайта, как в Chrome. Уже переведённое встаёт сразу, без запроса.
- **Видно, что идёт перевод**: сразу появляется «Страница переводится…», а
  страница меняется по мере ответа, не всё в конце.
- **Если переводчик не ответил**, браузер так и говорит («Переводчик не
  ответил или временно ограничил запросы»), а не делает вид, что перевёл.
  Google ограничивает частые запросы с одного адреса примерно на час.

Исправлено:

- **Адресная строка**: время или дробь («10:30», «3/4») открывали адрес
  вида `http://0.0.0.10:30/` — теперь это поиск. Путь к файлу на диске
  (`C:\Users\…\page.html`) теперь открывает файл, как в других браузерах
  (если открытие файлов разрешено в настройках).
- **Настройки**: текстовое поле, покинутое дважды подряд, сохраняло одно и
  то же значение два раза.

## 0.1.16

Добавлено:

- **Velocity можно сделать браузером по умолчанию.** Windows 10 и 11 не
  дают программам назначать себя браузером по умолчанию и не позволяют
  вызвать для этого системное окно — выбор делает сам пользователь в
  Параметрах Windows. Поэтому браузер теперь регистрируется в Windows как
  браузер (для текущего пользователя, без прав администратора; это делает
  и установщик, а удаление программы убирает регистрацию), умеет узнать,
  выбран ли он, и открывает Параметры Windows прямо на своей странице, где
  остаётся нажать одну кнопку (в Windows 10 — на странице приложений по
  умолчанию, в пункте «Веб-браузер»). Пока Velocity не выбран, при запуске
  в окне появляется панель «Сделать основным» / «Больше не спрашивать»; то
  же — в Настройках → Общие → «Браузер по умолчанию», где виден и текущий
  выбор. Velocity заявляет только веб-адреса (`http`, `https`), не
  локальные файлы `.html`.

Исправлено:

- **Закрытие окна с идущими загрузками.** Предупреждение «Загрузки ещё
  выполняются» показывало только последнее окно; любое другое закрывалось
  сразу — загрузки в нём обрывались, а в списке загрузок навсегда (до
  следующего запуска) оставались «в процессе». Теперь каждое окно с
  загрузками сначала предупреждает, а закрытое всё равно окно отменяет
  свои загрузки и отмечает их прерванными («окно закрыто»).
- **Записи о загрузках в приватном окне** удалялись при закрытии последнего
  приватного окна, только если оставалось открытым ещё какое-то окно. Если
  приватное окно было единственным, записи лежали до следующего запуска —
  теперь удаляются сразу, как и обещано в SECURITY.md.
- **Ключ безопасности / passkey в окне расширения** (например, Bitwarden при
  входе в GitHub) снова мог закрыть окно: если страница расширения не была
  готова при первой попытке, защита больше не пыталась включиться.
- **Перевод страниц не находил текст в open shadow DOM** — на страницах из
  веб-компонентов (например, chat.deepseek.com) перевод сообщал, что
  переводить нечего. Теперь текст собирается и внутри открытых shadow root.
- **Adblock Plus не устанавливался** — его пакет (около 72 МиБ, после
  распаковки около 320 МиБ из-за наборов правил Manifest V3) превышал
  пределы. Пределы подняты до 256 МиБ на пакет и 512 МиБ после распаковки.
- **Списки блокировки в формате hosts**: строка с несколькими именами
  (`0.0.0.0 a.example b.example`) блокировала только первое. Теперь все
  имена строки до комментария `#`.
- **Список исключений (`@@`) не был ограничен по размеру**, в отличие от
  списка блокировки; теперь у обоих один предел.
- **Проверка адреса по спискам блокировки** для имени из тысяч коротких
  частей занимала время, растущее как квадрат его длины, — на каждом
  запросе к такому адресу. Теперь время линейно.
- **Импорт закладок из файла молча обрезался** на 50 000 записях — сообщение
  об итоге выглядело так, будто импортирован весь файл. Теперь браузер
  говорит, что часть файла не импортирована.
- **Поиск в списке загрузок не находил русские имена без точного
  совпадения регистра**: «отчёт» не находил «Отчёт.pdf» — SQLite сравнивает
  без учёта регистра только латиницу. Теперь регистр не важен в любом
  алфавите.
- **Имя скачанного файла, которое Windows приняла бы за устройство**,
  исправлялось не во всех случаях: теперь и `con .txt` (пробел перед точкой),
  `CONIN$`/`CONOUT$` и `COM¹`–`LPT³` (Windows считает надстрочные цифры
  номерами портов) получают в начало `_`, как уже `nul.txt` и `COM1.log`.
- **Два профиля, запущенные одновременно, могли столкнуться** при первом
  обновлении общей базы (`global.db`): второй процесс повторял уже
  выполненное обновление схемы или сразу получал «database is locked».

## 0.1.15

Исправлено:

- **Авторизация по ключу безопасности в окне расширения (например,
  разблокировка Bitwarden при входе в GitHub) обрывалась с ошибкой.**
  Системный диалог ключа безопасности или passkey забирает у окна
  расширения фокус точно так же, как диалог выбора файла — но защиты от
  этого у него не было, и окно закрывалось прямо во время ожидания
  ответа. Теперь окно расширения узнаёт о начале такой операции
  (`navigator.credentials`) так же, как уже узнаёт о клике по кнопке
  выбора файла, и не закрывает себя, пока она идёт.
- **Переводчик страниц мог ошибочно пометить новую страницу
  «переведённой»**, если пользователь переходил на другой адрес во время
  перевода, пока шёл запрос к сервису. Теперь перевод проверяет, что
  вкладка всё ещё на той же странице, прежде чем применить результат.
- **Окно расширения можно было держать открытым обманом.** Сигнал «открыт
  диалог выбора файла» — это просто слово самой страницы, и любое
  расширение могло послать его без настоящего диалога, блокируя этим
  открытие окон всех остальных расширений. Теперь он ограничен по
  времени (пятью минутами — намного больше, чем нужно настоящему
  диалогу).
- **Прокси мог зависнуть без ответа навсегда** на запросах с телом
  (`POST` и подобных) — если сервер назначения принимал запрос и
  замолкал, вкладка просто бесконечно ждала без всякой ошибки. Теперь
  ожидание ограничено тем же сроком, что и для обычных запросов.
- **Секреты протокола REALITY (VLESS) не затирались в памяти** после
  использования — зависимость, отвечающая за постквантовую часть обмена
  ключей, собиралась без включённого зануления памяти, и её ключ
  оставался в освобождённой памяти процесса. Теперь зануляется явно, как
  и остальные секреты в коде прокси.
- **Перенос профилей Chrome и Chromium можно было подделать** символической
  ссылкой или NTFS junction — тем же способом, каким раньше можно было
  подделать путь в `profiles.ini` Firefox (исправлено в 0.1.12). Теперь то
  же правило — не следовать по ссылкам — действует и здесь.

## 0.1.14

Добавлено:

- **Перевод страницы теперь происходит прямо на ней**, а не переходом на
  копию на другом адресе. Раньше перевод отправлял адрес страницы в
  Google Переводчик и показывал её версию на `translate.goog` — у
  GitHub, например, это означало выход из аккаунта, потому что сессия
  принадлежит только настоящему адресу. Теперь браузер читает текст
  самой страницы, переводит его тем же (бесплатным, без ключа) способом,
  каким это делают встроенные переводчики настоящих браузеров, и
  подставляет перевод обратно в ту же страницу — адрес, сессия и вход в
  аккаунт не меняются. «Показать оригинал» просто отменяет замену на
  месте, без обращения к сети. Как и раньше, в сеть уходит только текст
  страницы — через собственную маршрутизацию браузера, так что
  обязательный прокси действует и здесь.

Исправлено:

- **Import в окне расширения всё же не открывался.** 0.1.13 исправила
  это только для разрешения File System Access (`showOpenFilePicker`) —
  но большинство расширений, включая обычный способ сделать кнопку
  Import, используют простой `<input type="file">`, для которого движок
  вообще не присылает браузеру никакого события. Теперь сама страница
  расширения сообщает о клике по такому полю, и окно не закрывает себя
  в момент появления системного диалога.
- **Окно расширения всё равно могло закрыться с открытым диалогом
  файла** — но не из-за потери фокуса (это уже чинили), а из-за
  переключения вкладки, открытия другого окна расширения, перехода в
  полноэкранный режим, изменения размера окна и ещё нескольких похожих
  причин, которые не знали про открытый диалог вовсе.
- **Старый ответ об измерении размера окна расширения мог достаться
  другому окну**, открытому на его месте (другой клик по той же кнопке,
  или по кнопке другого расширения) и получить чужой размер.
- Необязательные («optional») разрешения на сайты расширения показывались
  устаревшим способом: `*.co.uk` или `*.github.io` в необязательных
  разрешениях выглядели как один узкий сайт, хотя при обычных
  разрешениях правильно показываются как «все сайты».
- **Установка пакета расширения могла тихо откатить его на более старую
  версию** — без предупреждения, если предложенный пакет оказывался
  старше уже установленного.

## 0.1.13

Исправлено:

- **Import в окне расширения (Bitwarden, Cookie-Pro) мог так и не
  открыться.** 0.1.12 разрешила такому окну щелчком пользователя
  открывать системный диалог выбора файла, но сам момент его появления
  забирает у окна фокус — а окно до сих пор закрывало себя на любой
  потере фокуса, считая это уходом в другое приложение, и диалог не
  успевал появиться. Теперь окно знает об этом заранее (с того же
  разрешения, что открывает диалог) и не закрывается, пока фокус не
  вернётся.
- **Новая версия Bitwarden открывалась в очень узком окне.** Способ,
  которым окно расширения узнаёт собственную ширину страницы, не умеет
  её узнать у страницы, которая просто заполняет всё, что ей дали
  (`body { width: 100% }`, без собственной ширины где-либо ещё — именно
  так и устроен настоящий попап Bitwarden) — измерение в таком случае
  даёт куда меньше, чем страница на самом деле рисует. Слишком узкий
  результат теперь заменяется размером, которым показываются окна
  расширений, не ответившие вовсе.
- **Загрузка, о которой браузер узнавал с запозданием, оставляла вкладку
  на странице с ошибкой, которой не было.** Переход, который на самом
  деле становится загрузкой файла, сперва выглядит для движка
  обрывом соединения; браузер ждёт объявления загрузки недолго (400 мс)
  и лишь потом показывает ошибку. Медленный сервер или прокси мог не
  успеть за эти 400 мс — вкладка получала страницу «не удалось
  подключиться», хотя файл при этом благополучно скачивался. Теперь в
  этом случае браузер возвращается на страницу, с которой начался
  переход — туда же, куда вела бы кнопка «Назад».

## 0.1.12

Добавлено:

- **Отметка и массовое удаление посещений на странице «История».** Флажок
  у каждой записи и панель «N выбрано» с кнопкой «Удалить выбранное» —
  так же, как это уже устроено на странице прокси.

Исправлено:

- **Режим PAC сбрасывался на «Прямое соединение» после каждого
  перезапуска браузера.** Настройки читались построчно в алфавитном
  порядке, а проверка требовала уже заданный адрес PAC раньше, чем до
  него доходила очередь; теперь все строки применяются и проверяются
  вместе.
- **Перенос из Firefox: путь в `profiles.ini` не был ограничен.**
  Подделанный файл мог указать на сетевую папку — это раскрывало пароль
  Windows-входа по SMB уже при одном открытии страницы переноса — или на
  произвольную папку на этом же компьютере. Пути теперь проверяются так
  же, как уже проверяются файлы распакованного расширения.
- **Страницы «Прокси» и «Приватность» могли через `settings.set`
  записать любую настройку браузера**, а не только те немногие, что
  принадлежат им самим. Список разрешённых ключей теперь проверяется для
  каждой страницы отдельно.
- **Обязательный прокси мог пропустить сон вкладки перед её выгрузкой из
  памяти**, если сон был отключён или задан дольше выгрузки — так
  вкладка выгружалась сразу, минуя остановку её скриптов.
- **Расширения.** Окно отдельного расширения (например, экспорт
  Cookie-Pro) обрывало любую загрузку и отказывало в любом разрешении —
  перенос файлов через системный диалог, а с ним и вход через Bitwarden,
  не мог работать. Теперь загрузки в таком окне идут тем же путём, что у
  вкладки, а щелчок пользователя разрешает буфер обмена и выбор файла.
  Закрытие окна по потере фокуса больше не рвёт начатую им загрузку — окно
  прячется и ждёт её конца, как уже делает закрытая вкладка. Всплывающие
  меню и окна расширений обрезались по прямому углу поверх скруглённой
  рамки — обрезка теперь идёт по той же кривой.
- Расширение, чьи файлы пропали с диска (удалены антивирусом или
  вручную), показывалось в списке расширений как исправно работающее;
  теперь страница «Расширения» и меню на панели отмечают его как
  неисправное.
- Открыть страницу расширения, которому движок отказал, можно было
  напрямую, минуя кнопки, которые уже это запрещали, — запрет теперь
  действует и на этом уровне.
- **Закладки.** Диалог выбора файла для импорта иногда просто не
  открывался (известная особенность WebView2), а «Отмена» навсегда
  подвешивала кнопку импорта. Теперь диалог открывается надёжно, а отмена
  и ошибка чтения файла не блокируют страницу.
- Перенос закладки в другую папку мог прерваться на середине (нехватка
  места на диске, сбой) и оставить её без родительской папки — невидимой
  для браузера, хотя и живой в базе. Перемещение теперь выполняется одной
  неделимой операцией.
- Перенос cookie при переносе из другого браузера не повторял попытку при
  повреждённом снимке файла источника, в отличие от закладок и истории —
  а это именно тот файл, который чаще всего меняется во время работы
  браузера. Сбой записи закладок или истории также больше не выбрасывает
  уже прочитанные cookie, которые с этим хранилищем вообще не связаны.
- **Прокси.** Невалидный ответ обычного HTTP-прокси (неразборчивая строка
  статуса, несколько промежуточных ответов подряд без финального) мог
  быть принят за единственный ответ запроса и дать браузеру повторно
  использовать это соединение не по адресу; такое соединение теперь
  закрывается с ошибкой, а не передаётся дальше как есть.
- Режим «один прокси на сайт» мог не включать обязательный прокси вовсе,
  если отказали все прокси пула.
- Прокси, который браузер уже признал неисправным, мог молча остаться
  выбранным после не связанного со сбоем изменения настроек (например,
  перегруппировки прокси).
- Резервный маршрут «вместо прямого соединения» на деле никуда не был
  привязан — порт никто не слушал.
- Редактирование прокси (в отличие от его добавления) не проверяло, не
  совпадает ли новый адрес с уже существующим прокси.
- Буфер с именем пользователя и паролем прокси очищался из памяти только
  в итоговом виде; промежуточные копии теперь тоже стираются.
- Ответ прокси «нужен пароль» (407) мог быть ошибочно принят за ответ
  самого прокси, когда на самом деле так ответил сайт через туннель.
- **VLESS (Vision).** Короткий первый пакет от сервера мог сбить разбор
  кадров на весь остаток соединения. Признак TLS-согласования искался
  только в границах одного пакета — если он приходил по частям,
  оптимизация прямой передачи незаметно не включалась.
- **Домены на вьетнамском и похожих языках** показывались в закодированном
  виде (`xn--…`) вместо букв — таблица «безопасных» алфавитов не включала
  диапазон, где лежат вьетнамские буквы с тоновыми знаками.
- Восстановление нескольких окон после сбоя сводило вкладки всех окон в
  одно; выход для установки обновления не спрашивал про идущие загрузки,
  в отличие от закрытия последнего окна, — теперь спрашивает всегда.
- Переход по Esc выходил из полноэкранного режима окна, но не из
  полноэкранного режима самой страницы (например, видео).
- Переименование профиля могло оставить в окне имя, которое база
  отказалась сохранить (например, из-за управляющего символа в нём).
- Установщик обновления писал файл установки под предсказуемым именем без
  защиты от подмены между проверкой контрольной суммы и запуском; имя
  теперь непредсказуемо, а запись идёт без доступа для других программ и
  без права перезаписать существующий файл.
- Хранимый пароль прокси (Windows): при повреждённых или подделанных
  данных часть расшифрованного пароля могла остаться в памяти, не
  стёртой, дольше, чем для любого другого исхода той же операции.
- Вставка большого готового списка блокировки (из текста или файла)
  могла завершиться с ошибкой вместо аккуратного обрезания по размеру,
  если граница обрезки приходилась на середину буквы не из латиницы.
- **Интерфейс.** Всплывающие панели (меню вкладки, палитра адресной
  строки) иногда падали с ошибкой, если фокус терялся, пока панель ещё
  ждала ответа браузера. Полоса вкладок стала доступна с клавиатуры: Tab
  переходит на активную вкладку, стрелками — между вкладками. Команда
  браузеру, которая никогда не отвечает, больше не подвешивает страницу
  навечно. Время «60 мин назад» больше не показывалось вместо «1 ч
  назад» на границе часа.
- Страница «Прокси»: неудачный предпросмотр ключа после удачного раньше
  показывался как провал загрузки; объяснение маршрута не обновлялось
  при смене правил или прокси в другом окне.
- Страница «Настройки»: смена состояния где-то ещё во время загрузки
  списка расширений могла запросить список дважды.
- Цвета и вид интерфейса: кнопка закрытия окна при наведении не была
  привязана к общей переменной цвета; выбор цветовой темы не по
  умолчанию вместе со светлой темой терял настройку прозрачности фона;
  заголовок страницы не обрезался, если не помещался в строку; резервные
  цвета значков расширений не совпадали с настоящими.
- Добавлена доступность с клавиатуры и автоматическая проверка интерфейса
  для кнопок окна (свернуть/развернуть/закрыть), поиска на странице, пунктов
  «Закрепить»/«Выключить звук» в меню вкладки и перетаскивания окна за
  пустое место полосы вкладок.

## 0.1.11

Добавлено:

- **Кнопка «Расширения» на панели инструментов, как в Edge.** Значок-пазл
  открывает меню расширений: у каждого — значок, кнопка «Закрепить на
  панели» и меню «…» (окно расширения, параметры, удаление, управление);
  внизу — «Управление расширениями» и Chrome Web Store. Закреплённые
  расширения стоят значками рядом с адресной строкой, и щелчок открывает
  окно расширения прямо под значком. Установленные расширения закреплены
  сразу; открепить можно в меню, правым щелчком по значку или на странице
  расширений («Показывать на панели»). Окно закрывается щелчком в другом
  месте, клавишей Esc или самим расширением. Если для окна открыть
  инструменты разработчика («Проверить» в его контекстном меню или F12),
  щелчок по панели инструментов или в другом приложении его больше не
  закрывает — только Esc, щелчок по странице, кнопка расширения, переход на
  другую вкладку, изменение размера окна, другое всплывающее окно или само
  расширение. Меню говорит, если на этой странице расширения не работают
  (страницы браузера), если они заработают только после перезапуска или
  удержаны обязательным прокси.
- **Расширения из Microsoft Edge Add-ons.** В окне «Из магазина…»
  принимается адрес страницы расширения в Edge Add-ons, а загрузка, которую
  начинает сайт Edge Add-ons, открывает обычную установку Velocity.
  Идентификатор без адреса ищется сначала в Chrome Web Store, затем в Edge
  Add-ons. Окно установки и список расширений говорят, из какого магазина
  расширение. Microsoft раздаёт пакеты Edge Add-ons без шифрования: Velocity
  узнаёт адрес, версию и контрольную сумму пакета у службы обновлений Edge
  по защищённому соединению, пробует взять файл по защищённому соединению и
  лишь если не вышло — без шифрования, и принимает его, только если
  контрольная сумма совпала, а подпись подтверждает расширение. Окно
  установки говорит, когда пакет пришёл без шифрования.
- **Перенос расширений.** Перенос из Chrome, Edge, Яндекс Браузера, Opera,
  Brave и Vivaldi переносит и расширения: в настройках показывается список
  расширений профиля, а выбранные заново устанавливаются из Chrome Web Store
  или Microsoft Edge Add-ons на странице «Расширения» после одного просмотра
  их разрешений — включёнными или выключенными, как были. Расширение,
  которое в Velocity уже установлено, обновляется и остаётся включённым или
  выключенным, на панели или в меню, как в Velocity: перенос не включает
  того, что пользователь выключил, и не выключает включённого, — просмотр и
  отчёт так и говорят. Распакованное расширение ставится копией его папки,
  только если его отметить и если папка на диске этого компьютера, а не на
  сетевом диске и не за ссылкой на сетевую папку. Настройки и данные
  расширений не переносятся; из Firefox расширения не переносятся.
- **Выбор папки для загрузок.** В настройках кнопка «Изменить…» открывает
  окно выбора папки Windows. Папка для загрузок задаётся только полным путём
  с буквой диска (`D:\Загрузки`): относительный путь («Загрузки») и сетевая
  папка (`\\сервер\папка`) больше не принимаются, а заданная так раньше папка
  заменяется папкой «Загрузки».

Исправлено:

- **Запросы разрешений** (камера, микрофон, местоположение и другие) и
  уведомление о заблокированном всплывающем окне относятся к вкладке,
  которая их вызвала, и видны, только пока эта вкладка открыта: «Разрешить»
  больше не может ответить сайту из фоновой вкладки. Если вкладку закрыть,
  запрос отклоняется. Сайт назван так же, как в адресной строке:
  «пример.рф», а не «https://xn--e1afmkfd.xn--p1ai»; имя, в котором
  латинская буква подменена похожей (faceƅook.com, lınkedin.com), и там и
  там показано в виде xn--….
- **Адресная строка** показывает в виде xn--… и имена сайтов, в которых
  обычная латинская буква подменена похожей на неё (ƅ вместо b, ǀ вместо l,
  ı вместо i): раньше такое имя выглядело как имя настоящего сайта. Буквы с
  заметными знаками (münchen.de, bucurești.ro) показываются как прежде.
- **Перенос из Edge.** Раньше перенос завершался ошибкой целиком, если не
  читалась история или закладки — например, когда Edge записывал историю,
  пока её копировали, — и тогда не переносились даже закладки. Теперь каждая
  часть переносится сама по себе (и у Firefox, где закладки и история лежат
  в одной базе): о том, что не перенеслось, сказано отдельно и с причиной. Файл, который другой браузер менял во время
  копирования, копируется заново. Edge обычно продолжает работать в фоне,
  когда все его окна закрыты (ускорение запуска), и держит файл входов на
  сайты (cookie) только для себя: теперь это названо причиной и сказано, как
  Edge закрыть полностью. Найдены все каналы Chrome и Edge (бета, для
  разработчиков, Canary), а профилем по умолчанию выбран тот, который
  открывали последним. Если Chrome или Edge шифруют входы на сайты так, что
  прочитать их может только он сам, страница переноса предупреждает об
  этом заранее и не отмечает cookie сама. Ошибки переноса сказаны словами
  Velocity и называют браузер; если поиск браузеров не удался, страница так
  и говорит и предлагает повторить. Если Edge или Chrome работает в фоне и
  держит файл закладок или истории закрытым, отчёт объясняет, что выключить
  (ускорение запуска, работа в фоне) или как завершить его в диспетчере
  задач.
- **Зависания.** Создание вкладки больше не может остановить окно навсегда:
  ожидание движка ограничено минутой, и во время ожидания доходят таймеры
  движка, которых раньше могло не быть, пока окно перерисовывалось. Панель
  инструментов больше не получает при каждом изменении вкладки весь список
  закладок со значками — только когда он изменился, а частые изменения
  объединяются. При запуске вкладки прошлого сеанса, кроме открытой, не
  загружаются, пока их не откроют. Перенесённые cookie передаются движку
  порциями, и между порциями окно отвечает. Открытие файла или папки из
  загрузок больше не может остановить окно, если Проводник отвечает
  медленно; если открыть не удалось, об этом по-прежнему сказано, а папку
  загрузок, которой нет (перемещена, удалена, диск не подключён), так и
  называют. Страница и окно «Загрузки» обновляют строки на месте и не чаще
  нескольких раз в секунду, поэтому кнопки под указателем не пропадают
  посреди щелчка, а при нескольких загрузках сразу окно «Загрузки» больше не
  замирает. Щит на панели больше не теряет щелчок, пока страница
  загружается. Очистка истории и номер новой загрузки больше не ждут базу
  данных в окне, а запасная вкладка больше не создаётся заново (окно при
  этом ждало) при изменении настроек, которые её не касаются. Проверка
  того, что к шлюзу подключается сам браузер, и проверка с распаковкой
  пакета расширения больше не занимают потоки, через которые идут
  соединения вкладок с прокси, а файлы расширения пишутся вне потока базы
  данных. Если окно всё-таки перестаёт отвечать дольше двух секунд, в
  журнал записывается, на каком действии это произошло, а когда оно снова
  отвечает — сколько оно не отвечало.
- **Узкое окно.** Кнопка меню «…», кнопка профиля и адресная строка с местом
  для имени сайта всегда остаются в окне, вплоть до наименьшей ширины 480
  пикселей, — в том числе рядом с предупреждением «Не защищено» или «Ошибка
  сертификата» и при масштабе страницы не 100 %. Сначала убираются
  закреплённые расширения, затем подпись индикатора маршрута (остаётся
  значок, имя маршрута — в подсказке), затем слова у значка слева в адресной
  строке, например «Не защищено» (остаётся значок, пояснение — в подсказке),
  затем кнопки «Домой» (Alt+Home), расширений, загрузок и защиты;
  расширения, загрузки и защита есть в главном меню.
- **Много вкладок.** Когда вкладки не помещаются, по краям полосы вкладок
  появляются кнопки прокрутки, колесо мыши прокручивает вкладки (как в
  Edge) и больше не переключает их, а перетаскиваемая вкладка у края полосы
  прокручивает её дальше.
- **Уведомления не мешают.** Уведомление больше не закрывает адрес и не
  перехватывает щелчки по панели: щелчки проходят сквозь него. Оно встаёт на
  свободное место панели, а если такого места нет — поверх панели закладок
  или, без неё, поверх вкладок, не заходя на кнопку новой вкладки.
  Уведомление исчезает через 3 секунды (предупреждение — через 4,
  уведомление о масштабе — через 2), а раньше — при первом щелчке или
  нажатии клавиши на панели или когда сочетание клавиш открывает адресную
  строку, главное меню, окно закладки или выбор прокси.
- **Меню и всплывающие окна.** Меню в невысоком окне прокручиваются, а не
  сжимают пункты; контекстное меню у нижнего края страницы показывается
  целиком над указателем. «Закрыть вкладки справа» и «Закрыть другие
  вкладки» неактивны, когда закрывать нечего. Папками на панели закладок и
  списком не поместившихся закладок можно управлять стрелками и Enter. В
  окне закладки кнопки такие же, как в других окнах, а звезда добавленной
  закладки — цвета акцента. Всплывающие окна больше не показывают
  английских сообщений. В окне «Загрузки» неудавшуюся или отменённую
  загрузку можно убрать из списка.
- **Защита на сайте.** Щит на панели и окно защиты показывают, что
  блокировка выключена для этого сайта («Выкл. на этом сайте»), во всех
  окнах, где открыт этот сайт. Переключатель в окне защиты показывает то,
  что сделал браузер, а не то, о чём просили: поддомен сайта, для которого
  блокировка выключена целиком, так и остаётся без неё, а для сайта по
  адресу IPv6 (например, http://[::1]:8080/) блокировку теперь можно
  выключить. Щиты остались только у блокировки рекламы и трекеров: у
  индикатора маршрута и страниц прокси свои значки (маршрут; маршрут с
  замком, когда прямые подключения запрещены; маршрут с предупреждением,
  когда прокси заблокирован или не отвечает). Число заблокированных запросов
  стоит над щитом и больше не закрывает его.
- На сайтах с адресами на кириллице (пример.рф) адресная строка выделяет
  только имя сайта, а не часть пути.
- Первый профиль называется «Профиль 1» на языке интерфейса, как в Edge, а
  не «Personal»; имя, которое дал пользователь, показывается как есть.
  Названия, которые начинаются с эмодзи, показываются целиком в плитках
  вкладок и закладок и в значке профиля.
- У всех путей к странице расширений и у её вкладки значок пазла, как на
  кнопке панели.
- **Настройки.** Поиск находит слова в любой форме («пароль» — «Предлагать
  сохранять пароли») и разделы по названию; слово ищется с начала, все слова
  запроса должны найтись. Поле поиска — вверху левой колонки, как в Edge. У
  каждого раздела свой адрес (velocity://settings/privacy): пункт меню «О
  браузере Velocity», перезагрузка, смена языка и кнопки «Назад» и «Вперёд»
  возвращают в нужный раздел. Неудачная проверка обновлений показана как
  неудачная, с причиной. Непринятый адрес домашней страницы или своей
  поисковой системы остаётся в поле, причина — под ним; «ya.ru» сохраняется
  как https://ya.ru. В «О браузере Velocity» видно, что нужен перезапуск, а
  сборка Windows названа по-русски. Кнопка «Домой» включается рядом с
  панелью закладок; из настроек можно перейти к профилям и менеджеру прокси.
  Одно название для одного: «О браузере Velocity», «Конфиденциальность»,
  «Тема», «Яндекс» — и в настройках, и в подсказках новой вкладки и адресной
  строки, и в контекстном меню. Переключатели, списки и поля названы для
  экранного диктора, цвета названы, фокус на цветах виден.
- **Страницы браузера.** Двойной щелчок по «Сохранить» или «Создать» в
  диалоге больше не создаёт вторую закладку или второй профиль; Enter в
  однострочном поле выполняет основное действие, но не удаление: удаляет
  только сама кнопка (щелчок, Enter или пробел на ней), а Enter в списке,
  например в периоде очистки истории, ничего не удаляет; Tab не уходит из
  диалога. История при быстром вводе в поиск показывает результаты
  последнего запроса, а «Показать более ранние» не пропускает посещения с
  одинаковым временем. Папку закладок нельзя выбрать вложенной в неё саму, а
  неудачное изменение не сохраняет новое имя. Часто посещаемые сайты на
  новой вкладке стоят по центру, кнопку их удаления видно при переходе
  клавишей Tab, подсказки говорят «Перейти на вкладку» и называют поисковую
  систему. Страница производительности больше не сбрасывает фокус и нажатия
  при обновлении. Страница ошибки описывает ответ сайта по смыслу кода:
  страница не найдена, доступ запрещён, слишком много запросов, ошибка
  сервера. В светлой теме поля ввода белые с рамкой, как в Edge; у пунктов
  меню страниц «Закладки» и «История» и у кнопок «Загрузок» появились
  значки; английские подписи «PID» и «URL» заменены русскими.
- **Магазин расширений.** Тексты ошибок говорят, в каком магазине нет
  расширения, и не советуют невозможного. Устаревшее предложение установки
  или вторая загрузка больше не отменяют другое предложение; расширение,
  запрошенное страницей магазина, пока страница расширений занята, не
  теряется, а предлагается после. Если для чтения или записи пакета не
  удалось запустить поток, страница расширений сообщает об ошибке, а не
  ждёт бесконечно. В приватном окне кнопки окна и параметров расширения на
  странице расширений неактивны и объясняют почему; флажок «Показывать на
  панели» не теряет фокус клавиатуры.
- Параметры и окно расширения открываются в том движке, где работает
  текущая вкладка (у вкладок со своим прокси — своя копия расширения со
  своими настройками), а не всегда в движке обычных вкладок. У расширения,
  у которого есть только окно или только параметры, по запросу одного из
  них больше не может открыться другое.
- Встроенные расширения движка WebView2 (например, просмотр PDF) больше не
  попадают под удаление: Velocity убирает из движка только то, что
  установил сам. Раньше браузер при каждой синхронизации пытался их удалить,
  движок отказывал, и в журнале появлялись предупреждения.

## 0.1.10

Добавлено:

- **Установка расширений прямо со страницы Chrome Web Store.** Кнопка
  магазина больше не скачивает застревающий файл `.crx`: открывается обычная
  установка Velocity — с проверкой подписи пакета и списком того, что
  расширение сможет делать.
- **Поиск по настройкам**, как в Chrome и Brave: строка «Поиск настроек»
  находит параметры во всех разделах и подсвечивает совпадения, а также
  ведёт на страницы прокси, переноса данных, закладок, истории и профилей.
- **«О Velocity» — раздел настроек**, как «О браузере» в Brave: версия,
  движок, статус обновления и кнопка «Проверить обновления», справка,
  лицензии и сведения для поддержки понятными словами.
- **VOT в настройках:** Настройки → «Расширения» → «Закадровый перевод
  видео (VOT)» — установить или включить и выключить.
- **Перевод страниц.** Если страница не на вашем языке (по умолчанию — языке
  Windows), панель сверху предлагает перевести её; «Перевести страницу» есть
  и в главном меню. Переводит Google Переводчик: страница открывается через
  него только после нажатия «Перевести», и Google получает её адрес.
  «Показать оригинал» возвращает к странице; язык можно исключить
  («Никогда не переводить»), предложение — выключить в настройках.
- **Правило для открытого сайта из окна «Сетевой маршрут».** Сайт активной
  вкладки отправляется через выбранный прокси одной кнопкой (правило
  ставится первым в списке, страница перезагружается); там же правило
  убирается.
- **Перенос входов на сайты (cookie)** из другого браузера: Настройки →
  «Перенос данных» → «Входы на сайты (cookie)». Чтобы не входить на сайты
  заново. Cookie Firefox переносятся (кроме контейнеров и разделённых по
  сайтам); у браузеров на Chromium расшифровываются ключом текущего
  пользователя Windows. Chrome начиная с версии 127 шифрует cookie так, что
  прочитать их может только он сам: из него переносится мало или ничего, и
  отчёт говорит, сколько и почему. Просроченные cookie не переносятся;
  пароли по-прежнему не переносятся. Только Windows, только в обычные вкладки
  (не в приватные окна и не во вкладки с собственным прокси).

Исправлено:

- Выбор своей поисковой системы («Своя») больше не выдаёт ошибку: сначала
  спрашивается адрес с `%s`, неверный адрес объясняется по-русски.
- Блок обновлений больше не «висит» вне карточки; в «О Velocity» нет
  служебных строк вроде `Gateway { port: … }` и английского текста.
- Интерфейс вычитан целиком — все страницы, панель инструментов и
  всплывающие окна: короче и понятнее тексты; без английских слов и
  служебных строк в русском интерфейсе (единицы «МБ», «мс», причины ошибок
  загрузок, ошибки прокси и подписок, маршрут на странице ошибки); заголовки
  страниц больше не обрезаются кнопками, редкие действия («Импорт»,
  «Экспорт», «Проверить все») убраны в меню «Ещё»; ровнее таблицы, плитки и
  списки; «Показать более ранние» в истории скрывается, когда показывать
  нечего; загрузка неизвестного размера показывает бегущую полосу.
- «Kill switch» в окне маршрута называется по-русски: «Аварийная блокировка
  включена» — и показывается только тогда, когда она действительно действует.
- Панель инструментов и всплывающие окна: метка маршрута и сведения о сайте
  на русском («Напрямую», «Системный прокси», «Ротация · 3 прокси»);
  загрузка, которая ещё не началась, пишет «Начинается…», а не «0 Б» с
  предупреждающим значком; ошибки загрузок называют причину; прогресс
  загрузки — кольцо вокруг значка; при множестве вкладок они сужаются до
  значка, а активная всегда видна; уведомления не обрезают текст и кнопки.
- Главное меню помещается целиком даже на экране 1366×768 — «Настройки» и
  «О браузере» больше не уходят вниз. Для этого переключатель темы убран из
  меню, как в Chrome и Edge: тема меняется в Настройках → «Внешний вид».

## 0.1.9

Добавлено:

- **Кнопка «Открыть папку загрузок»** — на странице «Загрузки» рядом с
  «Очистить все» и в Настройках → «Загрузки».
- **Настройка «Уведомлять о начале загрузки»** (Настройки → «Загрузки»):
  короткое уведомление при начале скачивания можно выключить.

Изменено:

- **Длинные правила прокси сворачиваются.** Если в правиле больше трёх
  доменов, видны первые три и ссылка «показать ещё N»; список раскрывается и
  сворачивается обратно по щелчку.
- В Настройках → «Основные» → «Обновления» строка с текущей версией теперь
  оформлена так же, как остальные настройки.

## 0.1.8

Добавлено:

- **VOT — закадровый перевод видео (рекомендуемое расширение).** На странице
  «Расширения» появился список рекомендуемых; первым — VOT. «Установить»
  ставит его в один клик через тот же путь из Chrome Web Store, что и любое
  расширение (с проверкой подписи и показом разрешений). Это стороннее
  расширение с открытым кодом (MIT): Velocity его код не распространяет, при
  переводе оно отправляет данные о видео на серверы Yandex и промежуточные
  серверы проекта, и его возможности зависят от того, что движок WebView2
  даёт расширениям. Об этом сказано рядом с кнопкой.

Исправлено:

- **Главное меню больше не обрезается.** Если окно браузера низкое и меню в
  него не помещается, оно теперь прокручивается, а не прячет нижние пункты —
  «Настройки» и «О браузере» снова доступны.

Изменено:

- **Меньше памяти на фоновые вкладки.** Фоновая вкладка засыпает после 10
  минут простоя вместо 15 (сон — это WebView2 TrySuspend: память
  освобождается, а вкладка просыпается мгновенно). Внутренние страницы
  (`velocity://…`) в фоне освобождают свой процесс отрисовки уже к моменту
  засыпания, а не через два часа, — они не держат соединений и мгновенно
  загружаются заново. Оба таймера по-прежнему настраиваются в Настройках →
  «Вкладки» → «Память».

## 0.1.7

Добавлено:

- **Обновление по воздуху.** Браузер при запуске проверяет на GitHub, не вышла
  ли новая версия, и, если вышла, показывает об этом уведомление вверху окна и в
  Настройках. По кнопке «Обновить» установщик скачивается и запускается в один
  клик; перед запуском его байты сверяются с опубликованной рядом контрольной
  суммой (`SHA256SUMS.txt`), и при несовпадении установщик не запускается.
  И проверка, и загрузка идут тем же маршрутом, что обычные вкладки (с учётом
  прокси и правил). В Настройках есть кнопка «Проверить обновление» и
  переключатель уведомлений — их можно выключить. Только Windows; файлы релиза
  не подписаны, поэтому доверие к ним держится на `https` GitHub и контрольной
  сумме (подробнее — в `docs/SECURITY.md`).
- **Несколько доменов в одном правиле.** В правило маршрутизации («напрямую /
  через прокси / блокировать») можно вписать сразу несколько доменов — по
  одному в строке или через запятую (для YouTube это, например, `youtube.com`,
  `*.googlevideo.com`, `youtu.be`). Список с одной ошибочной записью не
  сохраняется целиком.

Изменено:

- Пункт «Производительность» убран из главного меню; панель производительности
  открывается из Настроек → «Вкладки» → «Память».

## 0.1.6

Добавлено:

- **Расширения.** Главное меню → «Расширения» (`velocity://extensions`):
  - установка из Chrome Web Store — вставьте адрес страницы расширения или
    его идентификатор. Пакет загружается по защищённому соединению тем же
    маршрутом, что и обычные вкладки (с учётом прокси и правил; в режимах
    «Системный прокси» и «PAC» браузер этого пути не знает и пакет не
    загружает — установите расширение из файла), и
    принимается, только если его подпись подтверждает, что это именно то
    расширение;
  - установка из файла пакета (`.crx` или `.zip`);
  - перед установкой браузер показывает, что расширение сможет делать —
    на каких сайтах читать и менять данные, видеть ли запросы, cookie, адреса
    открытых страниц, — и устанавливает его только после вашего согласия;
  - включение, отключение и удаление; кнопки «Параметры» и «Окно расширения»
    открывают страницы расширения во вкладках.

  Что нужно знать:
  - кнопок расширений на панели инструментов нет: движок WebView2 их не
    показывает. Расширение, которому для работы нужна кнопка на панели, может
    работать не полностью; какие из интерфейсов расширений движок
    поддерживает, заранее не известно;
  - первое расширение начинает работать после перезапуска браузера (об этом
    скажет страница), следующие — сразу;
  - страницы самого браузера — настройки, прокси, история, панель
    инструментов — расширениям недоступны; в приватных окнах расширения не
    работают;
  - расширение, которое просит управлять настройками прокси, не
    устанавливается: маршрутом трафика в Velocity управляет менеджер прокси, а
    движок отдаёт настройкам прокси расширения приоритет;
  - если прокси сделан обязательным и ждёт перезапуска браузера, расширения
    до перезапуска приостановлены — как и загрузка страниц: расширение может
    отправить запрос само, и он ушёл бы мимо прокси. Что было включено,
    остаётся включённым и после перезапуска снова работает;
  - расширения обновляются вручную — повторной установкой.

Что проверено, а что нет. Самотест на настоящем WebView2 устанавливает
расширение так же, как пользователь, — через страницу расширений — и
проверяет, что оно работает на веб-странице и не попадает ни на внутреннюю
страницу браузера, ни в панель инструментов, ни во всплывающее окно браузера
(все они для этого загружаются заново при работающем расширении), ни в
приватное окно; что движок выключает его, пока обязательный прокси ждёт
перезапуска; что после отключения и удаления оно перестаёт работать. Настоящие
пакеты (uBlock Origin Lite, Dark Reader) загрузчик браузера получает из Chrome
Web Store, они проходят проверку подписи и распаковываются — это проверено
вручную. Работа конкретных расширений в браузере не проверялась: в самотесте
запускается только расширение самого теста.

Изменено:

- в Windows интерфейс и внутренние страницы браузера открываются по адресам
  собственной схемы (`velocity-internal://…`), а не
  `https://velocity-internal.localhost/…`, как раньше. Снаружи ничего не
  изменилось. Это понадобилось для расширений: документ на адресе `https` —
  «сайт» для расширения с доступом ко всем сайтам, а адрес собственной схемы
  ему недоступен.

## 0.1.5

Добавлено:

- **Перенос закладок и истории из другого браузера.** «Настройки» → «Перенос
  данных» (или кнопка «Из другого браузера…» на странице закладок). Velocity
  находит на компьютере профили Chrome, Edge, Яндекс Браузера, Opera, Opera GX,
  Brave, Vivaldi, Chromium и Firefox; вы выбираете профиль и что переносить:
  - закладки с панели закладок того браузера попадают на панель закладок
    Velocity, остальные — в папку «Импортировано из …» в «Других закладках».
    Если на панели Velocity уже есть закладки, всё кладётся в такую папку на
    панели;
  - закладки, адрес которых уже есть в закладках Velocity, пропускаются, а
    история объединяется с имеющейся — поэтому перенос можно повторять:
    добавится только новое;
  - история — до 20 000 последних адресов, со счётчиками посещений и временем
    последнего посещения;
  - файлы другого браузера только читаются: его база копируется в каталог
    Velocity, читается копия, копия сразу удаляется. Закрывать тот браузер не
    нужно (то, что он сделал за последние секунды, может не попасть в
    перенос);
  - пароли, cookie, расширения, открытые вкладки и настройки не переносятся.
    Пароли и cookie другой браузер шифрует для себя; файлы, где они лежат,
    Velocity не открывает вовсе.

Что проверено, а что нет. Перенос из Chromium проверен на профиле, который
записал настоящий браузер (Chrome for Testing 158 в Linux: закладки созданы
его собственным механизмом закладок, история — посещением страниц), в том
числе пока этот браузер работал. Остальные браузеры семейства Chromium хранят
те же файлы в том же формате, но на их настоящих установках перенос не
запускался; формат Firefox проверен только на тестовых базах, собранных по
известной структуре его файлов. Если из вашего браузера что-то не перенеслось,
закладки можно перенести файлом HTML: экспорт закладок есть в каждом браузере,
импорт — на странице «Закладки».

## 0.1.4

Добавлено:

- **VPN-ключи VLESS — экспериментально.** В менеджере прокси появилась кнопка
  «VPN-ключ»: вставьте ключ `vless://…`, несколько ключей или ссылку подписки
  (`https://…`), с которой ключи загружаются. Добавленный ключ работает как
  прокси: его можно выбрать основным маршрутом, привязать к вкладке, указать в
  правиле для сайта, включить в ротацию. Поддерживается VLESS поверх TCP — без
  защиты, с TLS и с REALITY, в том числе поток Vision
  (`xtls-rprx-vision`). Ключи с другими транспортами (WebSocket, gRPC, XHTTP)
  и других протоколов браузер называет и пропускает;
- ключ хранится так же, как пароли прокси, — под защитой Windows (DPAPI). В
  списке видны только адрес сервера и способ защиты соединения;
- ссылка подписки не сохраняется: ключи загружаются, когда вы нажали
  «Загрузить ключи». Если сертификат сервера подписки не проходит проверку
  (обычное дело для адреса вида `https://IP:порт/…`), браузер ничего не
  загружает, показывает отпечаток сертификата и спрашивает; при согласии
  принимает только этот сертификат.

Почему «экспериментально». Клиент VLESS написан заново и проверен 65 тестами
на тестовом сервере, написанном вместе с ним, а детали сверены с исходным
кодом эталонной реализации (Xray). Но с настоящим сервером он автоматически
не проверялся. Если ключ не подключается, нажмите проверку в строке ключа
(значок графика) — она покажет причину; что поддерживается и чего ждать,
написано в `docs/PROXY.md`.

Исправлено:

- при редактировании прокси в поле «Заметка» вместо вашей заметки стоял
  служебный список (вроде `link_unencrypted,operator_sees_destinations`), и
  при сохранении он записывался как заметка.

## 0.1.3

Исправлено:

- индикатор маршрута в панели инструментов показывает, как открывается именно
  открытая страница. Если для её сайта есть правило — через прокси, напрямую
  или блокировка, — индикатор называет прокси из правила, а подсказка
  объясняет, почему маршрут такой. Раньше он показывал только общий режим:
  «Напрямую», хотя страница шла через прокси по правилу для сайта. То же для
  локальных адресов, которые идут мимо прокси, и для ротации со своим прокси
  у каждого сайта. Панель выбора маршрута тоже сообщает о правиле для открытой
  страницы;
- сообщения установщика на русском языке — вопрос «Удалить также данные
  браузера?» при удалении, предупреждение о запущенном браузере, вопрос об
  установке WebView2 — показывались нечитаемыми символами. Сборка теперь
  проверяет, что эти тексты попали в установщик такими, как написаны;
- переход, начатый в первые мгновения после ошибки загрузки (пока страница
  ошибки ещё не успела появиться), мог быть отменён этой страницей: вкладка
  оставалась ни с тем, ни с другим. Такой переход теперь выполняется заново.
  Нашёлся при выпуске этой версии: в одном из двух запусков проверки так
  сорвалась загрузка файла.

Добавлено:

- панель закладок показана сразу — раньше её нужно было включать в меню.
  Закладка, добавленная звёздочкой или Ctrl+D, появляется под адресной строкой
  со значком сайта. Скрыть панель: Ctrl+Shift+B или пункт главного меню; если
  вы уже включали или выключали её сами, ваш выбор сохраняется;
- закладки, которые не помещаются на панели, открываются кнопкой «…» в её
  конце, а закладки, хранящиеся вне панели, — папкой «Другие закладки»;
- папка на панели открывает вложенные папки на месте, с возвратом назад, и
  показывает значки сайтов;
- правый щелчок по закладке на панели: открыть в новой или фоновой вкладке,
  изменить, удалить.

## 0.1.2

Исправлено:

- смена темы применяется сразу ко всему: к панели инструментов, всплывающим
  панелям, страницам браузера, рамке окна и к цветовой схеме, которую
  получают сайты. Раньше панель инструментов и всплывающие панели оставались
  в прежней теме до перезапуска;
- тема «Как в системе» действительно следует за Windows и переключается
  вместе с ней. Раньше она всегда выходила тёмной;
- смена языка интерфейса тоже применяется сразу: панель инструментов,
  всплывающие панели и открытые страницы браузера загружаются заново на новом
  языке. Раньше новый язык получали только страницы, открытые после смены, а
  панель инструментов — после перезапуска;
- страница, которую сайт прислал вместе с кодом ошибки HTTP, остаётся на
  экране, как в любом браузере. Раньше её заменяла страница ошибки браузера,
  и, например, проверку Google «необычный трафик» (код 429) нельзя было ни
  увидеть, ни пройти. Страница браузера теперь появляется, только если сайт
  не прислал вообще ничего, и называет код ответа.

Добавлено:

- переключатель темы в главном меню: тёмная, светлая, как в системе;
- в светлой теме светлым становится и фон окна и вкладок до загрузки
  страницы — без тёмной вспышки.

О проверках «я не робот». Браузер их не обходит и не подменяет и к запросам
ничего своего не добавляет: самотест записывает заголовки, с которыми уходит
переход на сайт, и проверяет это. Показывать ли проверку, решает сайт —
главным образом по адресу, с которого пришёл запрос.

## 0.1.1

Первый выпуск на странице Releases.

Исправлено по замечаниям после первого запуска на компьютере пользователя:

- всплывающие панели («Загрузки», «Профили», «Защита», переключатель прокси)
  больше не обрезаются. Панель измеряла себя в границах прошлого размера
  своего окна, а ряд кнопок с длинными подписями не помещался в её ширину;
  теперь она измеряется по содержимому и расширяется под ряд кнопок;
- в адресах на странице ошибки и в менеджере прокси нет лишних промежутков:
  шрифт с лигатурами рисовал «www» и «://» одним знаком;
- панель «Защита» на внутренних страницах браузера не выдаёт «history» за
  сайт и прямо говорит, что блокировать там нечего.

Известные проблемы, исправления войдут в следующую версию:

- смена темы в настройках сразу меняет только внутренние страницы, а панель
  инструментов и всплывающие панели — лишь после перезапуска браузера;
- страница сайта, пришедшая с кодом ошибки HTTP, заменяется страницей ошибки
  браузера. Из-за этого не видна, например, проверка Google «необычный
  трафик» (код 429), и её нельзя пройти.

## 0.1.0

Первая сборка. Распространялась как артефакт сборки CI, на странице Releases
её нет.
