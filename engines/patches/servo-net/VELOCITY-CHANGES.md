# servo-net 0.8.0 — изменения Velocity

Это crate `servo-net` 0.8.0 из crates.io (проект Servo), подключаемый через
`[patch.crates-io]`. Он остаётся под лицензией MPL-2.0 (заголовки файлов
сохранены); изменения Velocity помечены в коде комментариями «Velocity:».

Изменены два файла кода, добавлен один и изменён `Cargo.toml`:

1. `connector.rs`, `ProxyConnector::call`: туннель через прокси (`CONNECT`)
   открывается на порт по умолчанию схемы адреса (http и ws — 80, https и
   wss — 443), если порт в адресе не указан (`with_known_port`). Раньше
   hyper-util брал 443 для любого адреса без порта, и `http://` сайт
   запрашивался на :443.
2. `websocket_loader.rs`, `start_websocket`: WebSocket идёт через тот же
   прокси, что и остальные запросы (`proxy_for` в `connector.rs` — те же
   настройки `network_http(s)_proxy_uri` и `network_http_no_proxy`), туннелем
   `CONNECT` (`connect_through_proxy`). Раньше WebSocket открывал прямое
   соединение с сайтом мимо прокси и сам разрешал его имя.

3. `Cargo.toml`: rusqlite 0.43 вместо 0.38 — та же SQLite, что у браузера
   (`links = "sqlite3"` не даёт собрать в одной программе две; см.
   engines/patches/SQLITE.md). Код не менялся.

4. `velocity_downloads.rs` (новый) и `http_loader.rs`, `http_network_fetch`:
   загрузки. В Servo их нет: любой ответ на переход он показывает
   (вложение — как страницу, архив — «Unknown content type»). Теперь ответ
   на переход (документ или кадр), который нужно сохранить, а не показать
   (`Content-Disposition: attachment` или тип, который Servo не показывает:
   не `text/*`, `image/*`, `audio/*`, `video/*`, XML или JSON; только
   2xx; без типа — нет, Servo его распознаёт сам), отдаётся обработчику
   браузера `velocity_downloads::set_handler`. Обработчик решает, брать ли
   его (`None` — оставить Servo), и получает тело по частям
   (`DownloadSink`) по тому же соединению: тот же прокси, те же cookies.
   Cookies и HSTS из ответа сохраняются как обычно. Переход получает пустой
   204 с `Cache-Control: no-store`, и Servo оставляет текущую страницу.
   Ссылки с `download` Servo не отмечает, поэтому браузер заранее говорит
   `velocity_downloads::expect_download(url, webview, name)`: следующий
   переход этого вида по этому адресу (в течение 30 с) — загрузка, каким бы
   ни был ответ. Имя из атрибута приходит в `DownloadStart::suggested_name`;
   имя от сервера (`Content-Disposition`) важнее.

5. `request_interceptor.rs`, `intercept_request`: встраивающему коду
   передаётся адрес, который загружается сейчас (`current_url`), а не первый
   адрес запроса. После редиректа перехват получал исходный адрес: браузер
   не мог ни проверить, куда ведёт редирект верхнего документа, ни ответить
   на него сам.

6. `hosts.rs`, `replace_host`: `localhost` и имена под ним
   (`app.localhost`) — этот компьютер (127.0.0.1), как требует RFC 6761 и
   как делают другие браузеры, что бы ни отвечал системный резолвер (многие
   не разрешают имена под `localhost`). Через прокси имя по-прежнему
   разрешает прокси.
7. `velocity_routes.rs` (новый), `connector.rs`, `http_loader.rs`,
   `resource_thread.rs`, `websocket_loader.rs`: свой путь в сеть у каждого
   вида. У Servo одна сеть на программу (прокси из настроек), а у вкладок
   Velocity разные: вкладка, привязанная к прокси, идёт через свой шлюз и
   больше никак (kill switch). Браузер задаёт виду маршрут —
   `velocity_routes::set_route(webview, Some("http://127.0.0.1:PORT"))` или
   `None` (напрямую), `clear_route` при закрытии. Каждый HTTP-запрос и
   WebSocket вида идёт своим маршрутом, по своим соединениям (у каждого
   маршрута свой клиент hyper и свой пул, `HttpState::route_clients`; через
   прокси — все соединения, без исключений `no_proxy`). Когда браузер задал
   хоть один маршрут, запрос вида без маршрута или без вида отклоняется, а
   не уходит напрямую. Адрес WebSocket, который не удалось прочитать, —
   ошибка, а не прямое соединение. Без вызовов `set_route` всё как раньше
   (прокси из настроек).
8. `resource_thread.rs`, `velocity_partition_resource_threads` (новая):
   потоки ресурсов одного сетевого раздела браузера — так же, как общие
   (сертификаты из `certificate_path`), но со своей папкой и своим именем
   отчёта памяти (имя берётся один раз на программу, повтор роняет поток
   профилировщика памяти). Второе значение
   (неиспользуемая приватная сторона того же потока) нужно держать живым:
   иначе цикл потока крутится на закрытом канале. Разделы —
   `engines/patches/servo-constellation/VELOCITY-CHANGES.md`, пункт 3.


7. `cookie_storage.rs` (`cookies_for_embedder`), `resource_thread.rs`
   (`GetCookiesForUrl`, `EmbedderGetCookiesForUrl`): в cookies, которые
   получает встраивающий код, у cookie домена есть домен, у cookie одного
   хоста (хоста запрошенного адреса) его нет. Раньше у обоих был голый
   домен, и браузер не мог отличить одно от другого: импорт cookies из
   другого браузера не узнавал уже импортированные. То, что видят страницы
   (`document.cookie`, заголовки, `cookieStore`), не изменилось.
   `VelocityAllCookies` (`cookie_storage.rs` `velocity_all`,
   `resource_thread.rs`; сообщение — в патче servo-net-traits): все cookies
   хранилища для встраивающего кода, у каждого признак «только хост». Servo
   перечислял только сайты, и cookie одного хоста под сайтом
   (`www.example.com`) встраивающий код найти не мог.

9. `request_interceptor.rs`, `fetch/methods.rs`: внутренний редирект по
   ответу встраивающего кода. Ответ 307 с заголовком
   `x-velocity-internal-redirect` и `Location` не отдаётся странице, а
   запрос продолжается по адресу `Location` (правила расширений
   `declarativeNetRequest`: перенаправление на файл расширения или другой
   адрес). Без заголовка всё как раньше.

10. `velocity_routes.rs`, `refuse_route`: вид без пути в сеть — каждый его
    запрос отклоняется (как у вида без маршрута), даже если маршрутов ещё
    не задано ни одному виду. Для режимов, которые Velocity на Servo
    применить не может (системный прокси, PAC): не напрямую, а никак.

11. `resource_thread.rs` (`CoreResourceMsg::VelocityForget`, сообщение — в
    патче servo-net-traits), `connector.rs`
    (`CertificateErrorOverrideManager::velocity_forget`), `http_loader.rs`
    (`RouteClients::velocity_forget`): потоки сети забывают сеанс — cookies,
    HTTP-кеш, логины HTTP-аутентификации, HSTS, кеш CORS, исключения
    сертификатов, соединения маршрутов и TLS-сессии для возобновления
    (`tls_config` маршрутов теперь под `Mutex`, чтобы сменить хранилище
    сессий). Браузер вызывает это для приватных потоков, когда закрыт
    последний приватный вид: следующий приватный сеанс начинается с нуля.
    Соединения, занятые запросом в этот момент, доживают до его конца.

12. `velocity_downloads.rs` (`DownloadSink::paused`), `http_loader.rs`:
    загрузку можно приостановить. Пока встраивающий код говорит «на паузе»,
    тело ответа не читается (раз в 200 мс проверка), и сервер сдерживает
    само соединение. Долгую паузу сервер может оборвать: загрузка тогда
    кончается ошибкой, как при любом обрыве. У `tokio` включена функция
    `time`.

13. `request_interceptor.rs`, `intercept_request`: правка заголовков запроса
    по ответу встраивающего кода. Ответ с заголовком
    `x-velocity-modify-request` и заголовками `x-velocity-req-set`,
    `-append`, `-remove` (значение `имя: значение`, сколько правок — столько
    раз) не отдаётся странице: заголовки запроса меняются, и запрос идёт в
    сеть сам (правила расширений `declarativeNetRequest` с
    `modifyHeaders`). Заголовки, которые ставит только браузер (`host`,
    `content-length`, `connection`, `proxy-authorization`...), не меняются
    никогда. Без заголовка всё как раньше.

14. `velocity_responses.rs` (новый), `request_interceptor.rs`,
    `http_loader.rs`, `http_network_fetch`: правка заголовков ответа. Тот же
    ответ встраивающего кода, что в п. 13, может нести
    `x-velocity-res-set`, `-append`, `-remove`: правки ждут (по виду и
    адресу, до 2 минут) ответа на этот запрос и делаются в его заголовках
    сразу, как он получен из сети, до того как их читают cookies, политики
    страницы и кеш. Ответ, взятый из кеша, не правится. Заголовки, которыми
    читается тело (`content-length`, `content-encoding`,
    `transfer-encoding`, `connection`...), не меняются никогда.

15. `velocity_responses.rs` (`set_observer`, `Seen`), `http_loader.rs`:
    наблюдатель ответов. Каждый ответ, полученный из сети (после правок п.
    14): вид, адрес, метод, статус и заголовки. Браузер строит из них
    события `webRequest` (`onHeadersReceived`, `onResponseStarted`,
    `onBeforeRedirect`). Ответ из кеша наблюдателю не приходит.

Проверка: `engines/servo-netcheck`, workflow `.github/workflows/servo-netcheck.yml`.
