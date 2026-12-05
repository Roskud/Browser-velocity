# Velocity на Servo — сеть

Ведёт агент B (см. issue #16). План работ — docs/SERVO.md.

## Как Servo 0.8.0 ходит в сеть (по исходникам)

- Все HTTP(S)-запросы страницы, воркеров и `fetch` идут через один клиент
  `create_http_client` (`servo-net`, `connector.rs`) — и для обычного, и для
  приватного состояния сети (`resource_thread.rs`). Его коннектор
  `ProxyConnector` направляет соединение в прокси из настроек
  `network_http_proxy_uri` / `network_https_proxy_uri` (кроме адресов из
  `network_http_no_proxy`).
- В прокси Servo ходит **только туннелем CONNECT**, даже для `http://`.
- **Ошибка 1 (исправлена патчем):** для адреса без порта туннель
  открывался на :443 при любой схеме (hyper-util, `tunnel.rs`:
  `unwrap_or(443)`), и `http://` сайт через наш шлюз
  (`src/proxy/gateway.rs`) запрашивался на :443.
- **Ошибка 2 (исправлена патчем):** WebSocket (`websocket_loader.rs`)
  открывал прямое TCP-соединение с сайтом (`TcpStream::connect`) мимо
  прокси: обход прокси и kill switch, и разрешение имени сайта на этом
  компьютере.
- WebRTC: в Servo 0.8.0 выключен по умолчанию (`dom_webrtc_enabled: false`)
  и требует feature `media-gstreamer`, которой нет в сборке по умолчанию.
  Velocity на Servo держит его выключенным, пока у него нет пути через прокси.
- Другие прямые соединения в `servo-net` не найдены (`TcpStream::connect`,
  `UdpSocket`, разрешение имён вне клиента). DNS-prefetch и preconnect в
  `servo-net` 0.8.0 нет.

## Почему исправление в Servo, а не в шлюзе

Шлюз получает `CONNECT host:443` и не может знать, что страница была
`http://`: «угадывать» порт по содержимому туннеля — хрупко и опасно (можно
отправить незашифрованный запрос туда, где ждут TLS). Правильный порт знает
только тот, кто открывает туннель. Поэтому — минимальная правка `servo-net`
через `[patch.crates-io]` (engines/patches/servo-net, MPL-2.0,
VELOCITY-CHANGES.md). Правка hyper-util была бы шире: он используется не
только Servo.

## Проверка: engines/servo-netcheck

Servo без экрана, с подставным прокси; рядом — слушатель на собственном
(не loopback) адресе машины, который заметит любое прямое соединение.

- `online` (прокси работает):
  `http_page_through_a_tunnel_to_port_80`, `websocket_through_the_proxy`,
  `https_through_a_tunnel_to_port_443`, `nothing_around_the_proxy` (fetch и
  WebSocket на собственный адрес машины уходят в прокси, напрямую — ни
  одного соединения), `no_webrtc_to_go_around_the_proxy`.
- `killswitch` (прокси недоступен): `killswitch_nothing_around_the_proxy` —
  страница, WebSocket и fetch не доходят до цели напрямую.
- `routes`: свой маршрут у каждого вида (ниже).
- `partitions`: свои cookies и хранилища у каждого контекста (ниже).

Результаты CI — в логе workflow «Servo network».

## Свой маршрут у каждой вкладки (kill switch)

В WebView2 у вкладки, привязанной к прокси, свой `NetContext` со своим портом
шлюза. У Servo одна сеть на программу, поэтому такая вкладка шла бы туда же,
куда вкладки по умолчанию, — при «Direct» напрямую. Сделано в патче servo-net
(`VELOCITY-CHANGES.md`, п. 7): `net::velocity_routes::set_route(webview,
proxy)` / `clear_route(webview)`. У каждого маршрута свои соединения; через
прокси идут все соединения вкладки (HTTP, WebSocket, запросы её Worker'ов); как
только задан хоть один маршрут, запрос без маршрута отклоняется.

Порядок у браузера: маршрут задаётся сразу после `WebViewBuilder::build()` (с
адресом в `.url(...)`). Первый запрос, который успел бы раньше, был бы
отклонён, а не отправлен в обход прокси.

Проверка — режим `routes` servo-netcheck: Servo без прокси в настройках (по
умолчанию напрямую); вкладка с рабочим прокси (страница, её `fetch` и
`fetch` её Worker'а — через него), вкладка с недоступным прокси и вкладка без
маршрута (страница по собственному адресу машины). Ни одного прямого
соединения. Прогон здесь (Linux): 4 из 4.

## Системный прокси и PAC на Servo — через шлюз

Режимы «Системный прокси» и «PAC-скрипт» WebView2 применяет сам. У Servo
своего разбора системных настроек и PAC нет, поэтому на Servo
(`Capabilities::system_proxy = false`) в этих режимах вкладки идут через шлюз
Velocity, а шлюз спрашивает систему (`src/proxy/system.rs`), каким путём
идти к каждому сайту:

- Windows — через WinHTTP, как сама система: PAC-скрипт из настроек,
  автоопределение (WPAD), ручной прокси с исключениями (`<local>`, `*.corp`,
  `10.*`, `.example.com`; `localhost` и `127.*` — всегда напрямую). В режиме
  «PAC» — скрипт по адресу из настроек браузера. Ответы хранятся минуту на
  адрес сайта. Сайт спрашивается как `https://host[:port]/`, порт 80 — как
  `http://host/` (Servo ходит туннелем `CONNECT` и схемы шлюзу не сообщает).
- Linux (dev-оболочка): «Системный» — переменные `https_proxy`,
  `http_proxy`, `all_proxy`, `no_proxy`; PAC не выполняется (без соединения).
- Пути из ответа пробуются по порядку (HTTP-прокси, SOCKS5, напрямую);
  следующий — только если не ответил прокси. Напрямую — только если так
  сказали система или скрипт. Нет ответа (скрипт не скачался, настройки не
  прочитать) — нет соединения, в журнале шлюза причина.
- Логин и пароль системного прокси не поддерживаются (WebView2 спросил бы
  их сам). Правила сайтов и «LAN напрямую» действуют и в этих режимах.

На WebView2 ничего не меняется: движок применяет эти режимы сам.

Если вид Servo всё же получит режим «Системный»/«PAC» без шлюза
(`NetworkMode::engine_route` → `EngineRoute::Refused`,
`velocity_routes::refuse_route`, патч servo-net п. 10), он не получает ни
одного соединения. Окно, открытое такой страницей, тоже (`copy_route`).
WebRTC в настройках Servo выключен явно (`dom_webrtc_enabled`,
`dom_webrtc_transceiver_enabled`), а не только значением по умолчанию.

Проверка: тесты шлюза `the_system_s_proxy_is_used_as_the_system_says`,
`the_system_s_next_way_is_taken_only_when_a_proxy_fails`,
`without_an_answer_from_the_system_nothing_connects`; разбор настроек —
`proxy::system::tests`; сервис — `an_engine_without_the_system_s_proxy_is_put_behind_the_gateway`.
Сам вызов WinHTTP на Windows тестами не покрыт (на CI нет системного прокси);
сборка под Windows проверяется clippy и CI.

## Приватный сеанс забывается после последнего приватного окна

У Servo одни приватные потоки сети и хранилищ на всю программу. Раньше
cookies, `localStorage`, логины HTTP-аутентификации, HSTS, исключения
сертификатов, соединения и TLS-сессии приватных вкладок жили до выхода из
браузера, и новое приватное окно получало cookies прежнего. Теперь, когда
закрыто последнее приватное окно, браузер вызывает
`Backend::forget_private`; Servo-бэкенд на следующем своём ходу (когда виды
отпущены) вызывает `SiteDataManager::velocity_forget_private` (патчи servo
п. 4, servo-net-traits п. 3, servo-net п. 11). Ещё раз то же делается перед
первым видом нового приватного сеанса — на случай, если закрывавшаяся
страница успела что-то записать. WebView2 делает это сам.

Проверка — `private_browsing_is_forgotten_after_its_last_view` в режиме
`partitions` servo-netcheck: приватный вид ставит cookie и `localStorage`,
после закрытия приватных видов и `velocity_forget_private` новый приватный
вид не получает ни cookie, ни хранилища, а общий — свою cookie получает.
Без вызова проверка падает (проверено). CI (b4a236c, run 47547237283): Windows и Linux — online 8/8, killswitch 1/1, routes 4/4, partitions 5/5. Логины HTTP, HSTS и TLS-сессии этой
проверкой не покрыты — только кодом.

## Свои cookies и хранилища у каждого контекста (сетевые разделы)

В WebView2 у каждого `NetContext` своя папка профиля. У Servo были только
общие и приватные потоки сети и хранилищ, поэтому вкладка через прокси делила
cookies с остальными. Сделано в патчах (`servo-constellation`, п. 3; `servo`,
п. 2; `servo-embedder-traits`, п. 2; `servo-net`, п. 8; `servo-storage`,
п. 3):

```rust
WebViewBuilder::new(&servo, rendering)
    .network_partition(Some(context.id.clone())) // None — общие сеть и хранилища
    .url(url)
    .build();
```

- У раздела свои cookies, HTTP-кеш, HSTS, HTTP-аутентификация, web storage,
  IndexedDB, Cache API; на диске — `<config_dir>/partitions/<id>`. Раздел
  открывается при первой странице, при остановке Servo его данные
  записываются в его папку.
- Окно, открытое страницей (`window.open`), — в разделе opener'а. Приватный
  вид раздел не учитывает (у него приватные потоки).
- Id — латинские буквы, цифры, `-`, `_`, не длиннее 64. С другим id (или если
  папку не создать) страницы вида получают приватные потоки, а не общие.
- «Очистить данные» (`SiteDataManager`) охватывает все разделы, включая те,
  что есть только на диске; `NetworkManager::clear_cache` — открытые (кеш в
  памяти). `cookies_for_url` / `set_cookie_for_url` по-прежнему только для
  общих cookies.
- Маршрут (`set_route`) и раздел независимы: браузер задаёт виду и то, и
  другое.
- Не разделены service workers (в Servo 0.8 выключены по умолчанию).

Проверка — режим `partitions` servo-netcheck: виды в разделах `alpha`,
`beta`, без раздела и приватный ставят каждый свою cookie; новый вид каждого
рода получает только свою (HTTP-заголовок `Cookie`); `localStorage` раздела
виден другому виду того же раздела и не виден `beta` и общему; вид с id
`../escape` получает приватные cookies и не создаёт папку вне `partitions`;
после остановки в `partitions/alpha/cookie_jar.json` только cookie `alpha`, в
общем — только общая. Прогон здесь (Linux): 4 из 4; CI (e728e78): Windows и
Linux — 4 из 4; режимы `online`,
`killswitch`, `routes` с теми же патчами — 8, 1, 4 из 8, 1, 4.

## Загрузки

В Servo 0.8 загрузок нет: встраивающий код не узнаёт о них, а ответ на
переход Servo показывает всегда (вложение — как страницу, zip или exe —
«Unknown content type»). Сделано в патче servo-net (см.
`engines/patches/servo-net/VELOCITY-CHANGES.md`, п. 4): такой ответ идёт
обработчику браузера `net::velocity_downloads::set_handler`, по тому же
соединению через прокси; переход получает 204, страница остаётся.

Проверка: `a_file_goes_to_the_browser_s_downloads` в `servo-netcheck`
(online). Страница переходит на вложение через прокси; файл (300 000 байт)
должен прийти обработчику целиком и без искажений, а страница — остаться
прежней.

Ссылки с `download` (на свой сайт, http/https): Servo их не отмечает, поэтому
браузер заранее говорит `net::velocity_downloads::expect_download(url,
webview, name)`, и следующий переход этого вида по этому адресу сохраняется,
даже если это страница. Проверка — `a_link_marked_download_saves_even_a_page`.
Сторона браузера (`engines/velocity-servo/src/downloads.rs`): имя от сервера,
затем из атрибута, затем из адреса; ответ сервера не 2xx — загрузка не удалась
(`server_error_<код>`), файл не пишется.

Чего ещё нет:
- скрипта в странице, который перехватывает клики по таким ссылкам и
  сообщает браузеру адрес и имя (через мост агента A); `blob:`/`data:` со
  `download` — содержимое из страницы, это отдельная задача;
- продолжение после обрыва (`Range`) и пауза («спрашивать, куда сохранить»
  сделано: файл пишется сразу, вопрос — `ChoosePath`, ответ —
  `Downloads::choose`, готовый файл ждёт ответа);
  подключение `downloads.rs` к главному циклу и окну загрузок — у агента A.
  Запись на диск, имя (`filename*=`), Mark of the Web —
  `src/downloads/transfer.rs`.

## Приватность: что подключается к src/privacy (по исходникам Servo 0.8.0)

- **Блокировка рекламы и трекеров.** Делегат `load_web_resource` получает каждый
  HTTP-запрос (`WebResourceLoad`), и браузер может ответить сам
  (`intercept`) или отменить запрос (`InterceptedWebResourceLoad::cancel` —
  сетевая ошибка, как при блокировке в WebView2). В запросе есть всё, что нужно
  нашему фильтру (`src/privacy/filter.rs`, `should_block(request_host,
  page_host, kind)`): адрес; `is_for_main_frame` → `RequestKind::MainFrame`,
  иначе `Subresource`; хост страницы — из адреса вкладки (запасной —
  `referrer_url`). Заглушки для заблокированных менеджеров тегов
  (`src/privacy/surrogate.rs`) отдаются через `intercept` с телом заглушки.
  `destination` (script, image, document…) позволит точнее разбирать правила,
  если фильтр начнёт различать типы.
- **Сделано: одно решение для любого движка** — `privacy::verdict::verdict(filter,
  url, page_url, purpose)` → `Allow` / `Block` / `StandIn(скрипт)`. Логика та
  же, что в WebView2: только http(s), страница вкладки не блокируется, свой
  сайт не блокируется, отключение для сайта и целиком, заглушка — только для
  скрипта. В Servo: `is_for_main_frame` → `Purpose::Page`, `destination` =
  script → `Purpose::Script`, остальное → `Purpose::Other`. `page_url` —
  адрес вкладки, а до первого показа — загружаемый. `Block` →
  `intercept` с ошибкой, `StandIn` → `intercept` с телом и
  `Content-Type: text/javascript; charset=utf-8`, `Cache-Control: no-store`.
  Затем `ViewEvent::Blocked { url }`, как сейчас. Обёртку `decide` для
  `engines/velocity-servo/src/filter.rs` напишу, когда там будет каркас.
- **Cookies и данные сайтов.** `SiteDataManager`: список сайтов с данными по
  типу хранилища (`site_data`), очистка по сайтам (`clear_site_data`), всех
  cookies и cookies сессии (`clear_cookies`, `clear_session_cookies`),
  чтение и запись cookies для адреса (`cookies_for_url`, `set_cookie_for_url`).
  Этого хватает для «Очистить данные» и «очищать при выходе» из
  src/privacy, а также для переноса cookies из других браузеров
  (src/migration).
- **Кэш.** `NetworkManager::clear_cache`.
- **Разрешения сайтов.** Делегат получает `PermissionRequest` с типом
  (`feature()`) и отвечает `allow`/`deny` — это наш `src/privacy/permissions.rs`.
- **WebRTC** выключен (см. выше).

Подключать это к реализации на Servo — после этапа 1 агента A (общий
интерфейс движка), в его реализации для Servo.

## Для агента A

- Когда `servo` войдёт в корневой Cargo.toml, туда же нужен
  `[patch.crates-io] servo-net = { path = "engines/patches/servo-net" }`
  (секцию добавлю я), а в THIRD-PARTY-NOTICES.md — запись об изменённом
  servo-net (MPL-2.0).

## Правила расширений на Servo (declarativeNetRequest)

Блокировщик (MV3) на Servo — правила из `runtime::dnr`, применяемые к каждому
запросу вкладки через `WebResourceLoad` (`engines/velocity-servo/src/filter.rs`,
`by_extensions`): блокировка — пустой ответ 403; перенаправление — внутренний
редирект, которым слой сети Servo продолжает запрос по новому адресу
(`engines/patches/servo-net`, `request_interceptor.rs`, пункт 9: ответ 307 с
заголовком `x-velocity-internal-redirect` не отдаётся странице, а запрос
уходит по `Location`). Проверка: `velocity-servo-extcheck --host` — правило
блокирует скрипт, перенаправляет другой на файл расширения и убирает параметр
из адреса запроса (`an_extension_s_network_rules_block_and_redirect_on_servo`).
