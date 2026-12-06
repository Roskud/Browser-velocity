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
| `action` | кнопка расширения: `action` (V3), `browserAction`, `pageAction` (V2) — заголовок, значок (пути по размерам или пиксели), бейдж и его цвета, popup (с запросом в адресе), вкл./выкл.; значения для вкладки поверх общих, сбрасываются, когда вкладка уходит на другую страницу или закрывается; что делает клик (popup, `onClicked`, ничего) |
| `calls` | сторона браузера у моста `api.js`: `Runtime::from_part` принимает сообщение от части расширения (фон, своя страница, content script в кадре) и возвращает, что отправить каким частям (ответы, события, сообщения, порты) и что сделать браузеру (открыть, изменить, закрыть, перезагрузить вкладку, открыть настройки расширения); права и приватные вкладки проверяются здесь; content scripts получают только `runtime.sendMessage/connect` и `storage` (без `session`), как в Chrome; `button_clicked`, `tab_navigated`, `tab_closed`, `part_started/stopped` — события браузера |
| `resources` | что отдавать по `chrome-extension://<id>/<путь>` (для обработчика схемы, `ProtocolHandler` агента A): своим страницам — любые файлы расширения, веб-страницам и другим расширениям — только из `web_accessible_resources` (V2 — список, V3 — `matches`/`extension_ids`) с `Access-Control-Allow-Origin: *`; путь не выходит из папки (в том числе по ссылкам), `_metadata` не отдаётся; тип по расширению файла; CSP страниц: V3 — только свои скрипты и WebAssembly, расширение с более слабой политикой не обслуживается (как Chrome отказывается его загружать); V2 — политика из манифеста; страница фона `_velocity/background.html` |
| `access` | права расширения: API из `permissions`, сайты из оставленных пользователем host-шаблонов, `activeTab`, видимость адреса вкладки, приватные окна; `chrome.permissions` — запрос только того, что названо в манифесте (`optional_*`), выдача, отзыв (обязательные не отзываются), проверка покрытия шаблонов |
| `dnr` | `chrome.declarativeNetRequest` (MV3-блокировщики): статические наборы правил из `declarative_net_request.rule_resources` (включённые; переключение `updateEnabledRulesets` сохраняется), динамические (до 30 000, хранятся в папке данных) и сессионные (до 5 000) правила; `urlFilter` (`\|\|`, `\|`, `^`, `*`, регистр), `requestDomains`, `initiatorDomains`, `resourceTypes`, `requestMethods`, `domainType` и исключения; действия `block`, `allow`, `allowAllRequests` (страница вкладки и её запросы), `upgradeScheme`, `redirect` (`url`, `extensionPath`, `transform` с `queryTransform`). Лучшее правило расширения — по приоритету, затем allow > block > upgrade > redirect; между расширениями — block > redirect > upgrade. Права как в Chrome: с `declarativeNetRequestWithHostAccess` и для redirect нужен доступ к адресу; приватные вкладки — только если разрешены. `regexFilter` и `regexSubstitution` (`\0`–`\9`) — синтаксис RE2 через крейт `regex` (тот же синтаксис: без обратных ссылок и lookaround), с ограничением размера скомпилированного выражения; `isRegexSupported` отвечает по-настоящему (`syntaxError`, `memoryLimitExceeded`). `modifyHeaders` для заголовков запроса и ответа (`requestHeaders`/`responseHeaders`; `set`, `append`, `remove`; правила по убыванию приоритета, заголовок, уже тронутый правилом выше, нижним не меняется; нужен доступ к сайту; ниже приоритета `allow` не действует; заголовки соединения и обрамления — `host`, `content-length`, `connection`, `proxy-authorization`... — менять нельзя, такое правило неверно). Заголовки ответа меняются при получении ответа из сети; ответ из кеша не меняется; `content-length`, `content-encoding`, `transfer-encoding` в ответе менять нельзя. Вызов для слоя движка — `Host::net_request(&RequestInfo) -> Option<NetAction::{Block, Redirect(url), ModifyHeaders(правки)}>` на каждый запрос вкладки, «сторонний ли» запрос говорит движок (у него список публичных суффиксов). Индекс по домену и по трём символам шаблона: замер здесь (release, Linux) — 52 000 правил читаются за ~0,15 с, 1000 запросов сопоставляются за ~1 мс (без индекса по тексту было ~420 мс) |
| `windows_api` | `chrome.windows`: `get` (и `WINDOW_ID_CURRENT`), `getCurrent`, `getLastFocused`, `getAll` (`populate`, `windowTypes`) — из того, что браузер сказал хозяину об окнах (`Host::set_windows`) и вкладках; приватные окна — только расширениям, которым они разрешены; вкладки окна — с адресом, если расширение может его видеть. `create` (адрес — только своя страница расширения или сайт, как в сборке WebView2: разбор и проверка там же, `crate::extensions::windows`), `update`, `remove` — запрос браузеру (`Request::Window`), ответ `done(&pending, Ok(Some(window_id)))` даёт расширению окно. События `onCreated`, `onRemoved` (по `set_windows`), `onFocusChanged` (по `window_focused`; -1 — ни одно или приватное, которое ему не разрешено) |
| `alarms` | `chrome.alarms` (право `alarms`): `create` (`when`, `delayInMinutes`, `periodInMinutes`; не раньше чем через 30 с и не чаще раза в 30 с, как в Chrome; не больше 500 на расширение), `get`, `getAll`, `clear`, `clearAll`, `onAlarm` — фону, когда браузер вызывает `Host::tick(now)` (он возвращает, когда следующий); будильники — на время работы браузера |
| `tab_events` | события вкладок для расширений: `tabs.onCreated`, `onUpdated` (только изменившееся; адрес, заголовок и значок — если расширение может видеть адрес; обновление только того, что ему не видно, не приходит), `onActivated`, `onRemoved` (`isWindowClosing`, если в окне не осталось вкладок); приватные вкладки — только расширениям, которым разрешены приватные окна. Шлёт `Runtime::tabs_changed` фону и страницам расширения (не content scripts) при каждом `Host::set_tabs` |
| `calls::background_started` | `runtime.onInstalled` (`install`, или `update` с `previousVersion`) при первом запуске расширения или новой версии, иначе `runtime.onStartup` — один раз за запуск браузера; последняя версия — в `last-version` в папке данных расширения. `api.js` придерживает эти два события до первого слушателя: фон узнаёт о них, даже если браузер сказал раньше, чем выполнился его скрипт |
| `scripting` | `registerContentScripts`, `getRegisteredContentScripts`, `updateContentScripts`, `unregisterContentScripts`: проверка id, шаблонов и файлов (всё или ничего), сохранение между запусками (`persistAcrossSessions`) |
| дополнения G | `tabs.getCurrent` (вкладка страницы расширения, открытой в вкладке, например его настроек; у фона и окон — undefined), `tabs.getZoom/setZoom` (0,25–5, 0 — по умолчанию), `tabs.duplicate`, `tabs.move` (одна вкладка внутри своего окна; другое окно — отказ), `management.getSelf`, `chrome.extension.inIncognitoContext/getURL`, `runtime.getPlatformInfo`, `commands.getAll/onCommand` (`runtime/commands.rs`), `webNavigation` (`runtime/web_navigation.rs`: события верхнего документа, `getFrame/getAllFrames` для него), `scripting.executeScript/insertCSS/removeCSS` (`runtime/execute.rs`: верхний кадр; `func` уходит текстом и выполняется в мире страницы), `webRequest.onBeforeRequest`, `onBeforeSendHeaders` и `onSendHeaders` для наблюдения (заголовки — те, что запрос несёт, когда движок отдаёт его браузеру; добавленные сетевым слоем позже, вроде cookie, не видны; блокировать и менять нельзя; событий ответа — `onHeadersReceived`, `onResponseStarted`, `onBeforeRedirect`, `onCompleted`, `onErrorOccurred` — нет: слой движка ответов не слышит, нужна правка servo-net), `contextMenus` (`runtime/context_menus.rs`: `create` с id сразу, `update`, `remove`, `removeAll`, `onClicked`; контексты `page`, `selection`, `link`, `image`, `editable`, `all`, `%s`, `documentUrlPatterns`/`targetUrlPatterns`, checkbox/radio; пункты в меню страницы под именем расширения, вложенные — «родитель › пункт»; разделители, значки и контексты `frame`/`video`/`audio` не показываются; пункты живут, пока работает браузер). `sessions` (`getRecentlyClosed` — вкладки, закрытые в окне; `restore` — последняя или по id; окон в списке нет; адрес и название — только с правом на них), `idle.queryState` (только где система говорит о последнем вводе — на Windows, «active»/«idle»; «locked» не говорится; на других системах вызов отвечает ошибкой, а не выдуманным «active»; `onStateChanged` нет), `runtime.reload` (расширение читается с диска заново и стартует снова; хранилище остаётся), `offscreen` (`createDocument`/`closeDocument`: одна страница расширения, живущая скрытой, как фон; нужны `reasons` и `justification`; движок Servo её создаёт, `runtime.getContexts` нет), `tabs.captureVisibleTab` (png; нужен доступ к активной вкладке: `<all_urls>` или `activeTab`; снимок — страница активной вкладки окна, как она нарисована), `history`, `bookmarks` и `topSites.get` (`extensions/data_api.rs`: `history.search`, `getVisits`, `addUrl`, `deleteUrl`, `deleteRange`, `deleteAll`; `search.query` (поиск поисковой системой браузера: `CURRENT_TAB` — в данной или активной вкладке, `NEW_TAB` и `NEW_WINDOW` — в новой вкладке; проверено модульными тестами, живого прогона нет: он вышел бы в сеть), `identity` (`getRedirectURL`; `launchWebAuthFlow` только с `interactive: true`: страница входа открывается вкладкой, вызов отвечает адресом, на который страница пошла из `https://<id>.chromiumapp.org/`, сам адрес не запрашивается, вкладка закрывается; закрыл пользователь — «The user did not approve access.»; без `interactive` — «User interaction required.», ничего не пробуется молча; `getAuthToken`, `getProfileUserInfo` и прочее про аккаунт Google нет), `downloads.search` (`id`, `url`, `filename`, `mime`, `state`, `paused`, `query` со словами и «-слово», `limit`; загрузки приватных окон не видны), `erase` (только то, что не идёт), `pause`/`resume`/`cancel` (только по идущим; `onCreated`/`onChanged`/`onErased`: браузер раз в секунду сверяет список, пока кто-то слушает (поля `state`, `paused`, `error`, `endTime`, `filename`, `totalBytes`, `canResume`, `exists`; прогресс байтов событием не идёт); `download` не поддерживается: движок сохраняет ответ лишь когда он сам файл, и заставить его сохранить страницу нельзя), `bookmarks.getTree` (корень «0» с двумя папками), `get`, `getChildren`, `search`, `create` (без `parentId` — в «Другие закладки»; без `url` — папка), `update`, `move`, `remove` (папка только пустая), `removeTree`; адреса `javascript:` и корни закладок отвергаются; события `history.onVisited`, `bookmarks.onCreated/onRemoved/onChanged/onMoved` приходят по сверке базы раз в секунду, пока кто-то слушает (`onMoved` — только в другую папку; сдвиг места из-за соседей не сообщается; у `onVisited` просматриваются последние 100 страниц); `history.onVisitRemoved` и `bookmarks.import/export` не поддерживаются и говорят об этом; закладки в окнах обновляются сразу), `cookies` (`runtime/cookies_api.rs`: `get`, `getAll` (`url`, `name`, `domain`, `path`, `secure`, `session`), `set`, `remove`, `getAllCookieStores`; одно хранилище «0» — обычного профиля, куки приватных окон не читаются и не пишутся; нужны разрешение `cookies` и доступ к сайту куки; `onChanged`: движок об изменениях не сообщает, поэтому браузер раз в секунду сверяет куки обычного профиля, пока кто-то слушает, и говорит о разнице — с задержкой до секунды; причина `explicit`, `overwrite` (замена) или `expired`; изменение, случившееся и отменённое внутри одной секунды, не видно), `notifications` (`create`, `update`, `clear`, `getAll`, `getPermissionLevel`: уведомление показывается строкой в окне браузера под именем расширения, как уведомления сайтов; `iconUrl`, кнопки и прогресс не показываются; события `onClicked`/`onClosed`/`onButtonClicked` определены, но не приходят — строку нельзя нажать). Пути значков разбираются как адреса (`../icons/x.png` → `icons/x.png`). Страницы самого браузера никогда не доступны расширению (`Access::may_access`). |
| `host` | «хозяин» runtime, не зависящий от движка: держит `Runtime`, вкладки и окна браузера, запускает включённые расширения из плана браузера (`sync`: фон стартует, выключенное или удалённое останавливается, обновлённое перезапускается; расширение с плохим манифестом не запускается, а возвращается с причиной), ставит content scripts в кадр при начале документа (`document_started`), принимает сообщения частей (`message`: кто прислал — со слов слоя движка, не из сообщения; часть, которая не стартовала, не слышна), доставляет ответы и события, отдаёт браузеру то, что делает только он (`ForBrowser`: запросы и какие кнопки изменились), ответ браузера — `done` (созданная или изменённая вкладка уходит расширению как `tabs.Tab`) или `permission_decision`; клик по кнопке — `button_clicked` |

## Хозяин runtime и слой движка (`runtime/host.rs`)

Граница с агентом A (issue #16): движок — `PartIo`, всё остальное —
`Host`.

```rust
pub trait PartIo {
    fn deliver(&self, to: &Endpoint, message: &Value);          // в часть, через её мост
    fn start_background(&self, extension: &str, url: &str);     // скрытый вид фона
    fn stop_background(&self, extension: &str);
    fn inject(&self, tab: u64, frame: u64, injections: &[(String, Injection)]); // по run_at
}

let mut host = Host::new(Box::new(io), profile_dir.join("extension-data"));
host.sync(&plan.wanted, &|id| private_allowed(id));      // при каждом плане браузера
host.set_windows(all_windows); host.set_tabs(all_tabs); host.window_focused(Some(window)); // при изменениях
let next = host.tick(now_ms);                                // будильники: раз в несколько секунд или к next
host.document_started(tab, 0, &url);                      // документ вкладки начался
host.part_started(endpoint); host.part_stopped(&endpoint); // мост части ожил / исчез
let out = host.message(&endpoint, &url, &json);           // сообщение моста
for pending in out.requests { /* окно делает */ host.done(&pending, Ok(Some(tab_id))); }
// AskPermissions → вопрос пользователю → host.permission_decision(&pending, allowed)
// out.buttons_changed → перерисовать кнопки: host.button(id, Some(tab))
// клик по кнопке: host.button_clicked(id, tab) → Click::Popup(path) | Clicked | Nothing
// панель: toolbar::with_buttons(&mut bar, &|id| host.button(id, active_tab)) — заголовок,
//   бейдж и его цвета, «выключена во вкладке»; картинка — host.button_icon(id, active_tab, 32)
//   в карту extension_icons (data:-PNG из setIcon({imageData}) или файл расширения, не SVG)
```

Кнопка на панели (`ui/js/chrome/main.js`): заголовок — тот, что задало
расширение; бейдж (до 4 знаков, как в Chrome) — в правом нижнем углу, с его
цветами или цветом темы; выключенная во вкладке кнопка — приглушена. Пиксели
`setIcon({imageData})` `api.js` шлёт как `{width, height, rgba: base64}`
(`ImageData` не переживает JSON — раньше доходил `{}`), браузер делает из них
PNG (`runtime/button_image.rs`).

Проверено: 7 юнит-тестов `host` (запуск и остановка по плану, плохой
манифест и id, content scripts только на своих страницах и не в приватных
вкладках без разрешения, ответ вызвавшей части, вкладка из `tabs.create`,
кнопка и `onClicked`, закрытие портов со вкладкой). На Servo —
`velocity-servo-extcheck --host`: тот же пример расширения через `Host` и
маленький слой движка (`PartIo` с очередью, как у браузера): хозяин запускает
фон, ставит content script в страницу сайта и переносит его сообщение фону
(ответ `{"ok":true,"stored":{"hello":1},"tab":1}`), storage — в
`data/<id>/storage-local.json`, выключенное расширение останавливается и его
части больше не слышны. Прогон здесь (Linux): 4 из 4; шаг в workflow «Servo
extensions».

## Что Servo 0.8.0 даёт для расширений (по исходникам)

- **Свои схемы адресов.** `ServoBuilder::protocol_registry` и
  `ProtocolRegistry::register` (`servo-net`, `protocols/mod.rs`). Запрещены только
  `http`, `https`, `chrome`, `about`, поэтому `chrome-extension://<id>/…` браузер
  может отдавать сам: файлы расширения из его папки. `is_secure()` даёт
  безопасный контекст, `is_fetchable()` — `fetch()` своих файлов.
  **Origin.** По исходникам: `url` даёт незнакомой схеме непрозрачный origin,
  а Servo (`ImmutableOrigin::new`) создаёт новый при каждом вычислении.
  Страница расширения не совпадала бы по origin даже со своими файлами:
  модули с `crossorigin`, `fetch` своих файлов и `localStorage` не работали
  бы. Исправлено патчем `engines/patches/servo-url`: у `chrome-extension://<id>`
  свой origin (схема, хост), как в Chrome, и это безопасный контекст.
  Проверка — `extension_pages_have_their_own_origin` в servo-netcheck
  (страница расширения с модулем `crossorigin`, `fetch` своего файла,
  `localStorage`, `isSecureContext`, `self.origin`). Первый прогон на Linux:
  модули, `fetch`, `localStorage` и безопасный контекст работают.
  `location.origin` (и `new URL(...).origin`) остаётся `"null"`: Servo считает
  его по стандарту URL, где у незнакомой схемы origin непрозрачный. Chrome
  здесь от стандарта отступает, Servo — нет; origin документа (`self.origin`,
  проверки same-origin, хранилища) — `chrome-extension://<id>`. Расширение,
  которое сравнивает `location.origin`, увидит отличие от Chrome.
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
- Сделано (`resources.rs`): `background_path` даёт адрес страницы фона.
  Для V2 `background.page` — страница самого расширения. Для `scripts` и
  `service_worker` браузер собирает `_velocity/background.html`: скрипты
  подключаются по адресам, без встроенного кода (его запрещает CSP), worker —
  классическим скриптом или модулем по `"type"`. Перед worker'ом идёт
  `_velocity/worker-environment.js`: `skipWaiting`, `clients.claim/matchAll`,
  а `importScripts` бросает ошибку «not supported in Velocity yet». Делать его
  через синхронную загрузку и `eval` значило бы разрешить `eval` странице
  фона, то есть ослабить CSP. Signal Skip `importScripts` не использует.
- Жизненный цикл: в Chrome MV3-фон засыпает. Velocity на Servo держит его
  запущенным, пока расширение включено (проще и надёжнее), и пересматривает
  это, если это обойдётся заметной памятью.

## JS-часть API

`src/extensions/runtime/api.js` — объект `chrome` (и `browser`) для страниц
расширения и content scripts: `runtime` (`id`, `getURL`, `getManifest`,
`sendMessage`, `connect`, `lastError`, `onMessage`, `onConnect`, `onInstalled`,
`onStartup`), `storage.local/sync/session` с `onChanged`, `tabs` (`query`,
`get`, `create`, `update`, `remove`, `reload`, `sendMessage`, `connect`,
события), `i18n.getMessage`, `permissions`, `scripting` (есть, только пока выдано право `scripting`, как в Chrome), кнопка — `action`, `browserAction` или
`pageAction`, как в манифесте (все вызовы идут как `action.<имя>`). Решений в нём нет: каждый вызов уходит в браузер,
отвечает Rust-часть runtime.

Внедряется до скриптов расширения, после того как слой движка положил в
страницу:
- `__velocityExtensionTransport` — мост: `send(message)` в браузер и
  `onMessage(fn)` для сообщений из него (этап 3 агента A, с номером кадра);
- `__velocityExtensionId`, `__velocityExtensionManifest`,
  `__velocityExtensionMessages` (сообщения i18n уже на языке браузера, с
  разобранными `$NAME$`), `__velocityUiLanguage`,
  `__velocityExtensionPermissions` (API-права, которые у расширения есть
  сейчас: `access.all().apis`).

Внедрение content scripts: `Runtime::injections(tab, адрес, top, private)` —
скрипты из манифеста и зарегистрированные, только на страницах, к которым у
расширения есть доступ, и только в приватных окнах, где оно разрешено.
`permissions.request` браузер показывает пользователю
(`Request::AskPermissions`); ответ — `Runtime::permission_decision`. Chrome
требует, чтобы запрос шёл от действия пользователя: это проверяет слой
движка, у runtime этого сведения нет.

Сообщения моста:

| Куда | Сообщение |
|---|---|
| в браузер | `{type:"call", id, method, args}` — вызов API (`storage.local.get`, `tabs.query`…) |
| из браузера | `{type:"result", id, value}`, `{type:"error", id, message}` |
| из браузера | `{type:"event", name, args}` — `storage.onChanged`, `tabs.onUpdated`… |
| из браузера | `{type:"message", call, message, sender}` — сообщение этой части расширения |
| в браузер | `{type:"answer", call, value}` или `{type:"no-answer", call}` |
| в браузер | `{type:"port.post", port, message}`, `{type:"port.disconnect", port}` |
| из браузера | `{type:"port.open", port, name, sender}`, `{type:"port.message", port, message}`, `{type:"port.closed", port}` |

`runtime.connect`/`tabs.connect` — вызов, ответ на который — номер порта;
отправленное до ответа ждёт его. Сообщения другим расширениям не
поддерживаются (ответ — «Receiving end does not exist»). `runtime.connect`
открывает порт к фону расширения (в Chrome `onConnect` получают все его
страницы — здесь только фон; описать как отличие, если это где-то нужно).
Неизвестный метод отвечает ошибкой «… is not supported in Velocity yet», а не
молчанием.

Проверено в Chromium поверх заменителя моста:
`ui-tests/tests/extension-api.spec.js` (10 тестов). В Servo не проверено —
моста там ещё нет.

## Проверено на Servo: engines/servo-extcheck

Сквозная проверка runtime на живом Servo 0.8 (workflow «Servo extensions»,
Windows и Linux). Маленькое расширение MV3 (фон — service worker, content
script, `storage`):
- фон работает на странице, которую собирает браузер
  (`chrome-extension://<id>/_velocity/background.html`, `resources::serve_as`),
  заменители окружения worker'а подключаются первыми;
- `api.js` ставится в страницу фона и в страницу сайта через
  `UserContentManager` до скриптов страницы;
- мост — `prompt()` с меткой, который встраивающий код сразу закрывает (как
  `bridge.rs` агента A), ответы браузера выполняются в странице частью
  (`window.__velocityExtDeliver(...)`);
- content script отправляет сообщение, фон сохраняет его в
  `chrome.storage.local` и отвечает; файл `storage-local.json` на диске;
- content script читает storage своего расширения (решение пользователя, см. ниже);
- страница расширения не выполняет чужой скрипт (`data:`), CSP действует.
  Без CSP эта проверка падает — значит, она что-то проверяет.

Прогон здесь (Linux, debug): 5 из 5.

**Настоящие расширения в CI: `velocity-servo-extcheck --real <ubol|signal-skip>
<пакет.crx>`** (workflow «Servo extensions», шаги «uBlock Origin Lite on Servo» и
«Signal Skip on Servo», Windows и Linux). Пакеты скачиваются в CI с сервера
обновлений Chrome и в репозиторий не входят. Пакет читается так же, как браузер
его устанавливает (`Package::from_bytes`: подписи CRX, id из ключа), расширение
запускает хозяин runtime на Servo, страницы — из своего «веба» проверки (запросы
не уходят в сеть). Печатается каждый вызов API расширения и каждый отказ.
Согласие пользователя на разрешение даёт проверка (как нажатие «Разрешить»).
Прогон 47547237236 (b4a236c), Windows и Linux:
- **uBlock Origin Lite 2026.1204.2038** — 6/6: фон (модуль-worker) работает, ни
  один вызов не отклонён (в том числе ~1400 `isRegexSupported`,
  `updateDynamicRules`/`updateSessionRules`, `scripting.registerContentScripts`,
  `storage.session.setAccessLevel`); правила останавливают
  `securepubads.g.doubleclick.net/tag/js/gpt.js` — перенаправлением на заглушку
  uBOL (`web_accessible_resources/googletagservices_gpt.js`, на странице
  `googletag` есть); на странице сайта в Servo выполняется только скрипт сайта,
  скрипты рекламного сервера и трекера — нет; его content scripts (scriptlets,
  css-api и др.) ставятся в страницу и пользуются `storage.session`.
- **Signal Skip 3.0.3** — 7/7: фон и popup без отказов; переключатель YouTube в
  popup (щелчок по `<input aria-label="YouTube">`) просит `scripting` и
  `*://www.youtube.com/*`, фон регистрирует `opt-in-youtube`; на странице видео
  (своя страница проверки по адресу YouTube, не настоящий YouTube) его
  `content.js` ставится и читает настройки (`storage.local.get`) без отказов.
Не проверено этим: настоящие YouTube и рекламные сети в Servo, косметическая
фильтрация uBOL на настоящих сайтах, пропуск сегментов Signal Skip в видео.

**Signal Skip 3.0.3 на Servo** (`velocity-servo-extcheck <папка
распакованного расширения>` — разведка, а не проверка; пакет в репозиторий не
входит). Его настоящие фон и popup запущены через runtime браузера:
- фон (`background.js`, MV3 worker на странице браузера): `storage.local.get`,
  дважды `permissions.contains`, бейдж — без отказов, как в Chromium;
- popup (Vue, модули с `crossorigin`) отрисовался и показывает свои настройки
  («Signal Skip Enabled Version: 3.0.3 Sites: VK YouTube RuTube …»), его
  вызовы `storage.local.get/set`, `permissions.contains`, `tabs.query`,
  `action.setBadgeText` выполнены без отказов.
- **переключатель YouTube** (`EXPLORE_POPUP_SCRIPT` — щелчок по нему в popup;
  на вопрос о правах разведка отвечает «да»): popup просит
  `permissions.request({permissions: ["scripting"], origins:
  ["*://www.youtube.com/*"]})`, браузер спрашивает пользователя
  (`Request::AskPermissions`), фон получает `permissions.onAdded`, проверяет
  `permissions.contains`, `scripting.getRegisteredContentScripts` и регистрирует
  `opt-in-youtube` для `*://www.youtube.com/*` — весь путь на Servo.
Не проверено: окно разрешения в самом браузере (его делает агент A) и
`content.js` на настоящем YouTube.

**Найдено при проверке: `'self'` в CSP.** Servo проверяет `'self'` через
origin, который для незнакомой схемы непрозрачный, поэтому
`script-src 'self'` запрещал странице расширения её же скрипты (страница
фона загружалась, но ни один скрипт не выполнялся). `resources::serve_as`
дописывает рядом с `'self'` явный источник `chrome-extension://<id>` — это тот
же origin, политика не разрешает ничего лишнего.

## Content scripts без изолированного мира

В Servo нет изолированных миров: content script выполняется в мире страницы,
и её скрипты могут вызвать тот же мост и назваться content script'ом любого
кадра своего origin.

**Решение пользователя (2026-12-05): storage content scripts даётся, как в
Chrome** (`Runtime::content_script_storage = Granted`, по умолчанию):
`storage.local`/`sync` своего расширения и `storage.onChanged`; `session` и
остальные API — нет, как в Chrome. Цена, о которой сказано и в описании
pre-release: **скрипты сайта, на котором работает content script расширения,
могут читать и менять storage этого расширения** (только его, не других
расширений и не браузера). Расширение и так должно проверять сообщения от
content scripts, как любые данные от веб-страницы; `sender.frameId` и
`sender.url` в пределах origin могут быть подделаны. Надёжное решение —
изолированный мир в самом Servo; до него это отличие от Chrome.

Прежнее правило осталось режимом `ContentScriptStorage::SealedOnly`: content
script считается самой страницей и storage не получает, пока слой движка не
поручится за канал. Слой движка может пометить кадр `Runtime::part_sealed(endpoint)`. Так он
ручается, что канал этого content script'а недоступен скриптам страницы:
транспорт захвачен в замыкании обёртки, поставленной до скриптов страницы,
глобального имени у него нет, есть секрет кадра. Тогда content script
получает storage, как в Chrome. Сообщение само себя так пометить не может.

**Остаётся и после пометки — и это больше, чем «подсмотреть».** Скрипты
страницы выполняются раньше content script'а (`document_end`/`idle`) и могут
изменить общие для мира встроенные объекты. Даже если обёртка заранее
сохранила оригинальные `prompt` и `JSON.stringify`, их поведение зависит от
прототипов, которые страница может дополнить: например,
`Object.prototype.toJSON` или геттеры на `Array.prototype` меняют то, что
`JSON.stringify` выдаёт для сообщения content script'а. Так страница может не
только читать, но и **подменять** то, что content script отправляет
расширению (в том числе свои данные в его storage), не зная секрета канала.
Поэтому пометка закрытого канала защищает только от вызовов «от имени
content script'а» без него, но не от страницы, в мире которой он работает.
Надёжное решение — изолированный мир в самом Servo (отдельный global для
content scripts), это работа в движке. Это относится к режиму `SealedOnly`.

Это задевает Signal Skip: его `content.js` читает настройки из
`chrome.storage.local` (среди них id пользователя для телеметрии). С решением
выше он их получает; сайт (например, YouTube) технически может их прочитать.

## Проверка на Signal Skip 3.0.3

- Его страницы (`popup.html`, `settings.html`, `whatsnew.html`) подключают
  только свои скрипты-модули с `crossorigin` — с CSP V3 это совместимо.
  Модули грузятся с проверкой CORS. Если Servo даст `chrome-extension://`
  непрозрачный origin (не проверено, см. выше), их загрузка в своём же
  расширении может упасть — это первое, что смотреть на живом бинарнике.

Пакет скачан с сервера обновлений Chrome, в репозиторий не входит.
- Манифест: YouTube и RuTube — в `optional_host_permissions`, `scripting` — в
  `optional_permissions`; переключатель сайта в popup просит эти права, фон
  по `permissions.onAdded` регистрирует content script `opt-in-youtube`.
  Это же расширению нужно и в WebView2 (задача «переключатель YouTube»).
- Его настоящий `background.js` запущен в Chromium поверх `api.js` с
  записывающим заменителем моста: при старте — `storage.local.get`,
  `permissions.contains`, бейдж `NEW`; после `permissions.onAdded` —
  `scripting.registerContentScripts` с `opt-in-youtube`; ошибок нет. Это
  проверка формы API, не работы в Servo: там расширение ещё не запускалось.
- Тот же путь в Rust — тест
  `a_site_switched_on_by_the_user_gets_its_content_script` (`calls.rs`):
  запрос права, согласие, регистрация, внедрение на YouTube, после
  перезапуска браузера, отключение.
- Фон у него — MV3 service worker, в Velocity на Servo он пойдёт как страница
  (см. выше); `background.js` не использует API worker'а, только `chrome.*`.

## Чего нет и что не заявляется

- Совместимость с Chrome не заявляется без проверки на конкретных расширениях.
  Пакеты расширений для проверки берутся с сервера обновлений Chrome и в
  репозиторий не входят.
- `webRequest`: есть `onBeforeRequest`, `onBeforeSendHeaders`, `onSendHeaders`,
  `onHeadersReceived`, `onResponseStarted`, `onBeforeRedirect` для наблюдения (с фильтром `urls`/`types`/`tabId`; расширение должно иметь
  разрешение `webRequest` и доступ к адресу; запросы, остановленные правилом
  declarativeNetRequest, не показываются; `frameId` всегда 0). Слушатель с
  `blocking` отклоняется, как в Chrome для расширения не по политике. Ответные события
  (с заголовками ответа и `statusLine`) приходят, когда сеть Servo получила
  заголовки ответа (не из кеша), с тем же `requestId`, что у запроса;
  `onCompleted` и `onErrorOccurred` не определены: сеть не говорит, когда
  кончилось тело или запрос не удался.
  `nativeMessaging`, `debugger`, `identity` — пока нет. В
  `declarativeNetRequest` `modifyHeaders` не меняет ответ, взятый из кеша.
- `chrome.windows.create/update/remove` выполняет браузер: страница самого
  расширения открывается в окне системы с одной вкладкой (как у WebView2:
  `src/app/shell/extension_windows.rs`, не больше 8 окон на расширение), сайт —
  вкладкой окна браузера; окно закрывается вместе с расширением. Самотест
  `extension_runs_on_the_browsers_runtime` (Linux, Servo) открывает такое окно.
  Окна на Windows проверены только сборкой. Адрес другого расширения, файла
  и страниц браузера отклоняется.
- Content scripts ставятся только в верхний кадр вкладки (не в iframe): Servo
  выполняет код расширения только в верхнем документе
  (`evaluate_javascript`), а в кадр его пришлось бы вносить через `eval`
  (закрыт CSP страницы) и отвечать кадру нечем без правки Servo.
- `storage.managed` есть, но пуст и только для чтения (политик нет): `get` отдаёт `{}` или заданные по умолчанию значения, запись — ошибка.
- Нет вовсе (вызов отвечает «not supported» или `chrome.<имя>` не определён):
  `downloads.download`, `sidePanel`, `omnibox`,
  `tabGroups`, `declarativeContent`, `fontSettings`,
  `runtime.getContexts`, `tabs.detectLanguage/group`,
  `proxy`, `privacy`, `browsingData`,
  `readingList`, `devtools.*`. Chromium (WebView2) даёт расширениям все
  `chrome.*`; runtime браузера — только перечисленное в этом файле.
- В окне расширения (popup под кнопкой на панели) нет автозаполнения форм и
  сохранения паролей: у Servo их нет своих, а браузерные предлагаются в
  панели вкладки, которой у этого окна нет. Не сделано: самотест
  `extension_window_fills_forms_as_chosen` на Servo — skip с этой причиной.
