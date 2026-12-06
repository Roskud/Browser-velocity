# servo-constellation 0.8.0 — изменения Velocity

Crate `servo-constellation` 0.8.0 из crates.io (проект Servo), MPL-2.0;
изменения помечены комментариями «Velocity:».

1. `constellation.rs`, `handle_new_top_level_browsing_context`: новый WebView
   создаётся приватным, если так сказал встраивающий код
   (`NewWebViewDetails::is_private`). Раньше всегда `false`. Вспомогательные
   WebView (`window.open`) по-прежнему так же приватны, как их opener.
2. `constellation.rs`, `EmbedderToConstellationMessage::LoadUrl` и новая
   `velocity_abort_pending_loads`: загрузка, которую просит встраивающий код
   (адрес, набранный пользователем), отменяет навигацию этого WebView, которая
   ещё не завершилась, как в других браузерах. Раньше `load_url` в этом случае
   молча отбрасывал новую загрузку: адрес, введённый во время загрузки
   страницы, терялся. Навигации, начатые скриптом страницы, по-прежнему не
   отменяют ожидающую.
3. `velocity_partitions.rs` (новый), `constellation.rs`, `event_loop.rs`,
   `lib.rs`: сетевые разделы. WebView, которому встраивающий код дал раздел
   (`NewWebViewDetails::velocity_partition`), получает свои потоки ресурсов и
   хранилищ: cookies, HTTP-кеш, HSTS, HTTP-аутентификация, web storage,
   IndexedDB и Cache API — отдельно от других разделов и от WebView без
   раздела. Раздел хранится в `<config_dir>/partitions/<id>`, открывается при
   первой странице, его потоки останавливаются и записывают данные на диск при
   остановке движка (`handle_shutdown`). Окно, открытое страницей
   (`window.open`), — в разделе opener'а. Приватный WebView раздел не
   учитывает. Id раздела — латинские буквы, цифры, `-`, `_` (не больше 64);
   раздел, который нельзя открыть (неверный id, нет папки), получает
   приватные потоки — никогда не общие. Потоки раздела создаёт фабрика из
   `servo` (`NetworkPartitions`, общий с `SiteDataManager` и
   `NetworkManager`).
   Там же: страница вместо упавшей (`handle_panic_in_webview`) так же приватна, как та,
   которую заменяет; раньше она всегда получала общие сеть и хранилища.
   Не разделены: service workers (Servo держит их по origin на общих потоках,
   в 0.8 они выключены настройкой по умолчанию).
4. `constellation.rs`, `tracing.rs`, `Cargo.toml` (зависимость `servo-media`):
   выключение звука вкладки. На `VelocitySetAudioMuted(webview, muted)`
   (`engines/patches/servo-constellation-traits`) constellation запоминает
   WebView и вызывает `ServoMedia::mute` для каждого документа WebView во
   всех фреймах. Новый документ выключенного WebView сразу выключается,
   завершённый — забывается медиабэкендом. Плееры и аудиоконтексты,
   созданные позже в выключенном документе, выключаются в
   `engines/patches/servo-media-gstreamer`.
5. `constellation.rs`, `tracing.rs`, `Cargo.toml` (зависимость
   `servo-media-gstreamer`): громкость вкладки. На
   `VelocitySetAudioVolume(webview, level)` constellation запоминает уровень
   WebView (не 1) и задаёт его каждому документу WebView во всех фреймах
   (`servo_media_gstreamer::velocity_volume`); новый документ получает его
   сразу, завершённый — забывается.
6. `constellation.rs`, `tracing.rs`: на `VelocityStopLoading(webview)`
   constellation прерывает ожидающие навигации верхнего browsing context
   WebView (`velocity_abort_pending_loads`). `window.stop()` страницы этого
   не делает (в Servo 0.8 TODO: «should also send a AbortLoadUrl»), и
   кнопка «Остановить» не отменяла переход на медленную страницу.
