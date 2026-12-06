# servo 0.8.0 — изменения Velocity

Это crate `servo` 0.8.0 из crates.io (проект Servo), подключаемый через
`[patch.crates-io]`. Он остаётся под лицензией MPL-2.0 (заголовки файлов
сохранены); изменения Velocity помечены в коде комментариями «Velocity:».

1. `webview.rs`: `WebViewBuilder::private(bool)` — WebView создаётся приватным.
   Его страницы используют приватные сеть и хранилища Servo: свои cookies, кеш
   и хранилища, общие только с другими приватными WebView и не записываемые в
   профиль. Признак передаётся в `NewWebViewDetails::is_private`
   (`engines/patches/servo-embedder-traits`), а constellation создаёт с ним
   контекст просмотра (`engines/patches/servo-constellation`). Раньше каждый
   новый WebView был обычным: в Servo не было способа сделать приватное окно.
2. Сетевые разделы (`engines/patches/servo-constellation/VELOCITY-CHANGES.md`,
   пункт 3):
   - `webview.rs`: `WebViewBuilder::network_partition(Option<String>)` —
     раздел WebView, передаётся в `NewWebViewDetails::velocity_partition`;
   - `servo.rs`: `NetworkPartitions` с фабрикой потоков раздела (как общие:
     те же devtools, профилировщики, сертификаты, протоколы) — для
     constellation, `SiteDataManager` и `NetworkManager`;
   - `site_data_manager.rs`: список сайтов с данными и их удаление (cookies,
     `localStorage`, `sessionStorage`) охватывают все разделы, и те, что
     есть только на диске (они открываются); счётчик ответов —
     `usize` вместо `u8`. `cookies_for_url` и `set_cookie_for_url` — как
     раньше, только общие cookies;
   - `network_manager.rs`: HTTP-кеш (он в памяти) — и открытых разделов.

3. `site_data_manager.rs`, `SiteDataManager::velocity_all_cookies`: все
   общие cookies (не приватные и не разделов), у каждого признак «только
   хост» (патчи servo-net-traits и servo-net). Браузеру это нужно, чтобы
   читать cookies профиля целиком (импорт из другого браузера узнаёт уже
   имеющиеся).

4. `site_data_manager.rs`, `SiteDataManager::velocity_forget_private`:
   забыть приватный сеанс — cookies, `localStorage`/`sessionStorage`,
   HTTP-кеш, логины HTTP, HSTS, исключения сертификатов, соединения и
   TLS-сессии приватных видов (патчи servo-net-traits п. 3, servo-net
   п. 11). Раньше всё это жило до выхода из программы, и новый приватный
   сеанс получал cookies прежнего.

5. `webview.rs`, `WebView::set_audio_muted(bool)`: выключить или включить
   весь звук WebView (сообщение `VelocitySetAudioMuted` в constellation,
   см. `engines/patches/servo-constellation/VELOCITY-CHANGES.md`). В Servo
   не было способа выключить звук вкладки.

6. `webview.rs`, `WebView::set_audio_volume(f64)`: громкость медиаэлементов
   WebView (0–3, умножает громкость страницы), на всех её страницах
   (сообщение `VelocitySetAudioVolume`). Раньше браузер делал громкость
   скриптом в странице через Web Audio, а на Servo это не работало.

7. `webview.rs`, `WebView::velocity_stop_loading()`: остановка загрузки
   как по кнопке «Остановить» — прерывает навигацию, ещё не пришедшую
   (сообщение `VelocityStopLoading`).
