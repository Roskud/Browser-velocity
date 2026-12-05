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
