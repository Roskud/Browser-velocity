# servo-net 0.8.0 — изменения Velocity

Это crate `servo-net` 0.8.0 из crates.io (проект Servo), подключаемый через
`[patch.crates-io]`. Он остаётся под лицензией MPL-2.0 (заголовки файлов
сохранены); изменения Velocity помечены в коде комментариями «Velocity:».

Изменено только два файла:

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

Проверка: `engines/servo-netcheck`, workflow `.github/workflows/servo-netcheck.yml`.
