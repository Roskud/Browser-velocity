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

Проверка: `engines/servo-netcheck`, workflow `.github/workflows/servo-netcheck.yml`.
