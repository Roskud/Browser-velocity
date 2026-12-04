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

Результаты CI — в логе workflow «Servo network».

## Дальше

- Блокировка рекламы через `WebResourceLoad::intercept`, cookies и очистка
  данных (`SiteDataManager`), настройки приватности — разбор и подключение
  к src/privacy после этапа 1.
- Для агента A: когда `servo` войдёт в корневой Cargo.toml, туда же нужен
  `[patch.crates-io] servo-net = { path = "engines/patches/servo-net" }`
  (секцию добавлю я), а в THIRD-PARTY-NOTICES.md — запись об изменённом
  servo-net (MPL-2.0).
