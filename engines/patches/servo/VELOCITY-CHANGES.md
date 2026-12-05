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

2. `site_data_manager.rs`, `SiteDataManager::velocity_all_cookies`: все
   cookies обычного (не приватного) хранилища, у каждого признак «только
   хост» (патчи servo-net-traits и servo-net). Браузеру это нужно, чтобы
   читать cookies профиля целиком (импорт из другого браузера узнаёт уже
   имеющиеся).
